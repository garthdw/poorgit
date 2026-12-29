use super::*;
use crate::test_support::{
    check_each, git, more_paths_than_one_command_takes, open_repo, seed_repo,
};
use pretty_assertions::assert_eq;

/// A repository with `kept`, `changed` and `staged` committed, then `changed` changed,
/// `staged` changed and staged then changed again, `added` staged, `dir/new` untracked, and
/// `renamed` a staged rename of `moved`.
fn changed() -> Result<(tempfile::TempDir, Repo)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    git(path, &["init", "-q", "-b", "main"])?;
    for name in ["kept", "changed", "staged", "moved"] {
        std::fs::write(path.join(name), format!("{name}\n"))?;
    }
    git(path, &["add", "."])?;
    git(path, &["commit", "-q", "-m", "base"])?;
    std::fs::write(path.join("changed"), "changed again\n")?;
    std::fs::write(path.join("staged"), "staged again\n")?;
    git(path, &["add", "staged"])?;
    std::fs::write(path.join("staged"), "and again\n")?;
    std::fs::write(path.join("added"), "added\n")?;
    git(path, &["add", "added"])?;
    std::fs::create_dir(path.join("dir"))?;
    std::fs::write(path.join("dir/new"), "new\n")?;
    git(path, &["mv", "moved", "renamed"])?;
    let repo = open_repo(path)?;
    Ok((dir, repo))
}

fn statuses(repo: &Repo) -> Result<Vec<String>> {
    Ok(repo
        .working_tree()
        .status(50)?
        .into_iter()
        .map(|file| format!("{} {}", file.short_status.to_str_lossy(), file.path))
        .collect())
}

#[test]
fn discards_every_change() -> Result<()> {
    let (dir, repo) = changed()?;
    let files = repo.working_tree().status(50)?;
    discard(&repo, Discards::All, &files, &["dir"])?;
    assert_eq!(statuses(&repo)?, Vec::<String>::new());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("moved"))?,
        "moved\n"
    );
    assert!(!dir.path().join("dir").exists(), "left empty, it goes");
    Ok(())
}

#[test]
fn discards_more_files_than_one_command_takes() -> Result<()> {
    let (dir, repo) = repo_after("true")?;
    let files: Vec<PathBuf> = more_paths_than_one_command_takes()
        .iter()
        .map(|file| dir.path().join(file))
        .collect();
    std::fs::create_dir_all(files[0].parent().context("no directory")?)?;
    let write = |content: &str| {
        files
            .iter()
            .try_for_each(|file| std::fs::write(file, content))
    };
    write("committed")?;
    git(dir.path(), &["add", "."])?;
    git(dir.path(), &["commit", "-q", "-m", "many"])?;
    write("staged")?;
    git(dir.path(), &["add", "."])?;
    discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
    assert_eq!(statuses(&repo)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn discards_only_unstaged_changes() -> Result<()> {
    let (dir, repo) = changed()?;
    let files = repo.working_tree().status(50)?;
    discard(&repo, Discards::Unstaged, &files, &[])?;
    assert_eq!(statuses(&repo)?, ["A  added", "R  renamed", "M  staged"]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("staged"))?,
        "staged again\n"
    );
    assert!(
        dir.path().join("dir").is_dir(),
        "outside what was discarded, it stays"
    );
    Ok(())
}

/// A repository with `old`, `x`, `y`, `[id].ts` and `i.ts` committed, changed by `script`, a
/// shell script.
fn repo_after(script: &str) -> Result<(tempfile::TempDir, Repo)> {
    repo_stored_in("files", script)
}

fn init_base(path: &Path, ref_format: &str) -> Result<()> {
    let ref_format = format!("--ref-format={ref_format}");
    git(path, &["init", "-q", "-b", "main", &ref_format])?;
    for name in FILES {
        std::fs::write(path.join(name), format!("{name}\none\ntwo\nthree\n"))?;
    }
    git(path, &["add", "."])?;
    git(path, &["commit", "-q", "-m", "base"])?;
    Ok(())
}

fn run_script(path: &Path, script: &str) -> Result<()> {
    std::process::Command::new("sh")
        .args(["-c", script])
        .current_dir(path)
        .envs(crate::test_support::ISOLATED)
        .output()?;
    Ok(())
}

/// A `repo_after` with its refs in `ref_format`, which decides what reads its status.
fn repo_stored_in(ref_format: &str, script: &str) -> Result<(tempfile::TempDir, Repo)> {
    let key = format!("discard:{ref_format}");
    let dir = seed_repo(&key, |path| init_base(path, ref_format))?;
    let path = dir.path();
    run_script(path, script)?;
    let repo = open_repo(path)?;
    Ok((dir, repo))
}

fn discard(repo: &Repo, discards: Discards, files: &[File], directories: &[&str]) -> Result<()> {
    let directories: Vec<BString> = directories.iter().map(|path| (*path).into()).collect();
    let plan = repo.discard().plan(discards, files, &directories)?;
    repo.discard().carry_out(&plan)
}

/// Why discarding `files` is refused, having checked that it leaves everything as it was.
fn refusal(repo: &Repo, discards: Discards, files: &[File]) -> Result<String> {
    let before = contents(repo)?;
    let refused = discard(repo, discards, files, &[]);
    assert_eq!(contents(repo)?, before, "{refused:?}");
    let error = refused.err().context("it was discarded")?;
    Ok(format!("{error:#}"))
}

/// The index, and a sum of the whole working tree.
fn contents(repo: &Repo) -> Result<String> {
    let script = "git ls-files --stage && tar -cf - --exclude ./.git . | cksum";
    let output = std::process::Command::new("sh")
        .args(["-c", script])
        .current_dir(&repo.workdir)
        .output()?;
    Ok(String::from_utf8(crate::command::check_output(
        &[script],
        output,
    )?)?)
}

fn files_at(repo: &Repo, paths: &[&str]) -> Result<Vec<File>> {
    let files = repo.working_tree().status(50)?;
    Ok(files
        .into_iter()
        .filter(|file| paths.iter().any(|path| file.path == path.as_bytes()))
        .collect())
}

fn read(dir: &tempfile::TempDir, path: &str) -> Result<String> {
    Ok(std::fs::read_to_string(dir.path().join(path))?)
}

#[test]
fn leaves_a_new_file_where_a_discarded_one_was() -> Result<()> {
    for (script, chosen) in [
        ("git mv old new; echo mine > old", "new"),
        ("git rm -q old; echo mine > old", "old"),
    ] {
        let (dir, repo) = repo_after(script)?;
        let files: Vec<File> = files_at(&repo, &[chosen])?
            .into_iter()
            .filter(|file| !file.is_untracked())
            .collect();
        discard(&repo, Discards::All, &files, &[])?;
        assert_eq!(read(&dir, "old")?, "mine\n");
        assert_eq!(statuses(&repo)?, [" M old"]);
    }
    Ok(())
}

#[test]
fn leaves_what_replaced_a_new_file() -> Result<()> {
    for script in [
        "echo 1 > n; git add n; rm n; mkdir n; echo mine > n/mine",
        "git mv old n; rm n; mkdir n; echo mine > n/mine",
    ] {
        let (dir, repo) = repo_after(script)?;
        discard(&repo, Discards::All, &files_at(&repo, &["n"])?, &[])?;
        assert_eq!(read(&dir, "n/mine")?, "mine\n");
        assert_eq!(statuses(&repo)?, ["?? n/mine"]);
    }
    Ok(())
}

#[test]
fn restores_a_file_moved_into_a_directory_of_its_name() -> Result<()> {
    let (dir, repo) = repo_after("git mv old tmp; mkdir old; git mv tmp old/x")?;
    discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
    assert_eq!(statuses(&repo)?, Vec::<String>::new());
    assert!(read(&dir, "old")?.starts_with("old\n"));
    Ok(())
}

#[test]
fn refuses_to_restore_over_what_took_a_files_place() -> Result<()> {
    let replaced = "echo 2 >> y; git add y; echo 1 > new; ";
    for (script, chosen, kept) in [
        (
            "rm x; mkdir -p x/sub; echo mine > x/sub/mine",
            "x",
            "x/sub/mine",
        ),
        (
            "rm x; mkdir x; git init -q x; git -C x commit -q --allow-empty -m 1",
            "x",
            "x/.git/HEAD",
        ),
        (
            "mkdir d; echo 1 > d/f; git add d; git commit -qm d -- d; rm -r d; echo mine > d",
            "d/f",
            "d",
        ),
    ] {
        let (dir, repo) = repo_after(&format!("{script}; {replaced}"))?;
        let before = statuses(&repo)?;
        let mut files = files_at(&repo, &[chosen, "y", "new"])?;
        files.retain(|file| !file.is_untracked() || file.path == "new");
        assert_eq!(files.len(), 3, "{before:?}");
        for discards in [Discards::All, Discards::Unstaged] {
            refusal(&repo, discards, &files).context(script)?;
            assert_eq!(statuses(&repo)?, before, "nothing is discarded");
            assert!(dir.path().join(kept).exists());
        }
    }
    Ok(())
}

#[test]
fn refuses_to_unstage_what_took_a_files_place() -> Result<()> {
    for (script, chosen) in [
        (
            "git rm -q x; mkdir x; echo 1 > x/mine; git add x; echo 2 > x/mine",
            "x",
        ),
        (
            "mkdir d; echo 1 > d/f; git add d; git commit -qm d; git rm -qr d; echo mine > d; \
             git add d; echo 2 > d",
            "d/f",
        ),
    ] {
        let (_dir, repo) = repo_after(script)?;
        let before = statuses(&repo)?;
        let files = files_at(&repo, &[chosen])?;
        assert_eq!(files.len(), 1, "{before:?}");
        refusal(&repo, Discards::All, &files)?;
        assert_eq!(statuses(&repo)?, before);
        discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new());
    }
    Ok(())
}

#[test]
fn restores_a_file_whose_replacement_is_discarded_too() -> Result<()> {
    for script in [
        "rm x; mkdir -p x/sub; echo mine > x/sub/mine",
        "mkdir d; echo 1 > d/f; git add d; git commit -qm d; rm -r d; echo mine > d",
    ] {
        for discards in [Discards::All, Discards::Unstaged] {
            let (_dir, repo) = repo_after(script)?;
            discard(&repo, discards, &repo.working_tree().status(50)?, &[])?;
            assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
        }
    }
    Ok(())
}

#[test]
fn discards_new_files_however_they_are_new() -> Result<()> {
    let (dir, repo) = repo_after(
        "echo 1 > gone; git add gone; rm gone; echo 1 > intended; git add -N intended; \
         mkdir -p target; echo 1 > target/kept; ln -s target link; echo 2 >> x; \
         git rm -q --cached y; git add -N y",
    )?;
    let files = files_at(&repo, &["gone", "intended", "link", "x", "y"])?;
    assert_eq!(files.len(), 5);
    discard(&repo, Discards::All, &files, &[])?;
    assert_eq!(statuses(&repo)?, ["?? target/kept"]);
    assert!(!dir.path().join("intended").exists());
    assert!(dir.path().join("y").exists(), "HEAD has it");
    Ok(())
}

#[test]
fn deletes_the_directories_discarding_empties() -> Result<()> {
    let (dir, repo) = repo_after("mkdir -p a/b c; echo 1 > a/b/new; echo 1 > c/new")?;
    discard(
        &repo,
        Discards::All,
        &files_at(&repo, &["a/b/new"])?,
        &["a/b"],
    )?;
    assert!(dir.path().join("a").exists());
    discard(
        &repo,
        Discards::All,
        &repo.working_tree().status(50)?,
        &["."],
    )?;
    assert!(!dir.path().join("c").exists());
    Ok(())
}

#[test]
fn discards_unstaged_changes_beside_a_staged_deletion() -> Result<()> {
    let (_dir, repo) =
        repo_after("git rm -q y; echo 2 >> x; echo 1 > new; echo 1 > add; git add -N add")?;
    discard(
        &repo,
        Discards::Unstaged,
        &repo.working_tree().status(50)?,
        &[],
    )?;
    assert_eq!(statuses(&repo)?, ["D  y"]);
    Ok(())
}

/// Every status git gives a file that isn't conflicted, what makes it, and what is left of it
/// once its unstaged changes are discarded.
const STATUSES: &[(&[&str], &str, &[&str])] = &[
    (&[" M x"], "echo 2 >> x", &[]),
    (&[" T x"], "ln -sf y x", &[]),
    (&[" D x"], "rm x", &[]),
    (&[" A n"], "echo 1 > n; git add -N n", &[]),
    (&["?? n"], "echo 1 > n", &[]),
    (&["M  x"], "echo 2 >> x; git add x", &["M  x"]),
    (&["MM x"], "echo 2 >> x; git add x; echo 3 >> x", &["M  x"]),
    (&["MT x"], "echo 2 >> x; git add x; ln -sf y x", &["M  x"]),
    (&["MD x"], "echo 2 >> x; git add x; rm x", &["M  x"]),
    (&["T  x"], "ln -sf y x; git add x", &["T  x"]),
    (&["TM x"], "ln -sf y x; git add x; ln -sf i.ts x", &["T  x"]),
    (
        &["TT x"],
        "ln -sf y x; git add x; rm x; echo 2 > x",
        &["T  x"],
    ),
    (&["TD x"], "ln -sf y x; git add x; rm x", &["T  x"]),
    (&["A  n"], "echo 1 > n; git add n", &["A  n"]),
    (&["AM n"], "echo 1 > n; git add n; echo 2 >> n", &["A  n"]),
    (&["AT n"], "echo 1 > n; git add n; ln -sf y n", &["A  n"]),
    (&["AD n"], "echo 1 > n; git add n; rm n", &["A  n"]),
    (&["D  x"], "git rm -q x", &["D  x"]),
    (
        &["D  x", "?? x"],
        "git rm -q --cached x; echo 2 >> x",
        &["D  x"],
    ),
    (&["DA x"], "git rm -q --cached x; git add -N x", &["D  x"]),
    (&["R  n"], "git mv old n", &["R  n"]),
    (&["RM n"], "git mv old n; echo 2 >> n", &["R  n"]),
    (&["RT n"], "git mv old n; ln -sf y n", &["R  n"]),
    (&["RD n"], "git mv old n; rm n", &["R  n"]),
    (&["R  n", "?? old"], "git mv old n; echo 1 > old", &["R  n"]),
    // git finds a rename between the index and the working tree in each of these.
    (&[" A n", " D old"], "mv old n; git add -N n", &[]),
    (
        &[" D old", "DA x"],
        "git rm -q x; mv old x; git add -N x",
        &["D  x"],
    ),
    (
        &["RD m", " A n"],
        "git mv old m; mv m n; git add -N n",
        &["R  m"],
    ),
];

/// As `STATUSES`, but with a copy, which is an added file.
const COPIED: &[(&[&str], &str, &[&str])] = &[(
    &["A  n", "M  x"],
    "git config status.renames copies; cp x n; echo 2 >> x; git add .",
    &["A  n", "M  x"],
)];

/// The files that `repo_stored_in` commits.
const FILES: [&str; 5] = ["old", "x", "y", "[id].ts", "i.ts"];

/// A repository with a directory for each of `scripts`, where it has run beside `FILES` and
/// what `before` makes, both committed. For cases that leave each other alone, as making a
/// repository for each takes longer than all else.
fn repo_with_each(
    ref_format: &str,
    before: &str,
    scripts: &[&str],
) -> Result<(tempfile::TempDir, Repo)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let ref_format = format!("--ref-format={ref_format}");
    git(path, &["init", "-q", "-b", "main", &ref_format])?;
    let in_each = |script: &dyn Fn(usize) -> String| -> Result<()> {
        let scripts: Vec<String> = (0..scripts.len())
            .map(|index| format!("(cd {index}; {})", script(index)))
            .collect();
        std::process::Command::new("sh")
            .args(["-c", &scripts.join("\n")])
            .current_dir(path)
            .envs(crate::test_support::ISOLATED)
            .output()?;
        Ok(())
    };
    for index in 0..scripts.len() {
        std::fs::create_dir(path.join(index.to_string()))?;
        for name in FILES {
            // Unlike those of the other directories, or git would find renames between them.
            let content = format!("{index} {name}\n").repeat(4);
            std::fs::write(path.join(format!("{index}/{name}")), content)?;
        }
    }
    in_each(&|_| before.to_owned())?;
    git(path, &["add", "."])?;
    git(path, &["commit", "-q", "-m", "base"])?;
    in_each(&|index| scripts[index].to_owned())?;
    let repo = open_repo(path)?;
    Ok((dir, repo))
}

/// The `statuses` in each directory of a `repo_with_each`, without its name.
fn statuses_in_each(repo: &Repo, directories: usize) -> Result<Vec<Vec<String>>> {
    let mut each = vec![Vec::new(); directories];
    for file in repo.working_tree().status(50)? {
        let path = file.path.to_str_lossy();
        let (directory, path) = path.split_once('/').context("outside the directories")?;
        each.get_mut(directory.parse::<usize>()?)
            .context("no such directory")?
            .push(format!("{} {path}", file.short_status.to_str_lossy()));
    }
    Ok(each)
}

fn files_in_each(repo: &Repo, directories: usize) -> Result<Vec<Vec<File>>> {
    let files = repo.working_tree().status(50)?;
    Ok((0..directories)
        .map(|directory| {
            let prefix = format!("{directory}/");
            let within = files
                .iter()
                .filter(|file| file.path.starts_with_str(&prefix));
            within.cloned().collect()
        })
        .collect())
}

fn discard_every_kind_of_change(ref_format: &str) -> Result<()> {
    for cases in [STATUSES, COPIED] {
        let scripts: Vec<&str> = cases.iter().map(|(_, script, _)| *script).collect();
        let before: Vec<&[&str]> = cases.iter().map(|(before, _, _)| *before).collect();
        let left: Vec<&[&str]> = cases.iter().map(|(_, _, left)| *left).collect();
        for (discards, left) in [
            (Discards::Unstaged, left),
            (Discards::All, vec![&[][..]; cases.len()]),
        ] {
            let (_dir, repo) = repo_with_each(ref_format, "true", &scripts)?;
            assert_eq!(statuses_in_each(&repo, cases.len())?, before);
            for (files, script) in files_in_each(&repo, cases.len())?.iter().zip(&scripts) {
                discard(&repo, discards, files, &[]).context(script.to_string())?;
            }
            assert_eq!(statuses_in_each(&repo, cases.len())?, left, "{discards:?}");
        }
    }

    for hide in ["skip-worktree", "assume-unchanged"] {
        let hidden = format!(
            "echo 2 >> x; git add x; git update-index --{hide} x; echo 3 >> x; echo 2 >> y"
        );
        let (dir, repo) = repo_stored_in(ref_format, &hidden)?;
        let files = repo.working_tree().status(50)?;
        assert_eq!(statuses(&repo)?, ["M  x", " M y"], "{hide}");
        assert!(refusal(&repo, Discards::All, &files)?.contains(hide));
        assert_eq!(statuses(&repo)?, ["M  x", " M y"], "{hide}");
        assert!(read(&dir, "x")?.ends_with("2\n3\n"), "{hide}");
    }
    Ok(())
}

#[test]
fn discards_every_kind_of_change_gix_finds() -> Result<()> {
    discard_every_kind_of_change("files")
}

#[test]
fn discards_every_kind_of_change_git_finds() -> Result<()> {
    discard_every_kind_of_change("reftable")
}

const THEIRS: &str = "\
    git checkout -qb theirs; echo a > added; git mv old renamed-a; echo q >> x; git rm -q y; \
    echo q >> i.ts; git add .; git commit -qm theirs; ";

const COMMITTED: &str = "\
    git checkout -q main; echo m > added; git mv old renamed-b; git rm -q x; echo r >> y; \
    echo r >> i.ts; git add .; git commit -qm ours; ";

/// The same changes as `COMMITTED`, to a `HEAD` that only has the files they delete.
const STAGED: &str = "\
    git checkout -q main; echo r > renamed-a; git rm -q y i.ts; git add .; git commit -qm ours; \
    git rm -q renamed-a x; git checkout -q HEAD~ -- y i.ts; git mv old renamed-b; \
    echo m > added; echo r >> y; echo r >> i.ts; git add .; ";

const STASH: &str = "git reset -q --soft HEAD~; git stash -q; ";

fn discard_every_kind_of_conflict(ref_format: &str) -> Result<()> {
    let conflicts = [
        "AA added",
        "UU i.ts",
        "DD old",
        "UA renamed-a",
        "AU renamed-b",
        "DU x",
        "UD y",
    ];
    let scripts = [
        format!("{THEIRS}{COMMITTED}git merge theirs"),
        format!("{THEIRS}{COMMITTED}git cherry-pick -n theirs"),
        format!("{THEIRS}{STAGED}git cherry-pick -n theirs"),
        format!("{THEIRS}{STASH}{COMMITTED}git stash pop"),
        format!("{THEIRS}{STASH}{STAGED}git stash pop"),
    ];
    check_each(scripts, |script| {
        let conflict_repo = || -> Result<(tempfile::TempDir, Repo)> {
            let key = format!("discard:conflict:{ref_format}:{script}");
            let dir = seed_repo(&key, |path| {
                init_base(path, ref_format)?;
                run_script(path, &script)
            })?;
            let repo = open_repo(dir.path())?;
            Ok((dir, repo))
        };
        let (_dir, repo) = conflict_repo()?;
        std::fs::write(repo.workdir.join("new"), "new\n")?;
        let mut left = statuses(&repo)?;
        assert_eq!(left, [&conflicts[..], &["?? new"]].concat(), "{script}");
        let files = repo.working_tree().status(50)?;
        refusal(&repo, Discards::Unstaged, &files)?;
        for conflict in conflicts {
            let (_, path) = conflict.split_at(3);
            std::fs::write(repo.workdir.join(path), "edited\n")?;
            discard(&repo, Discards::All, &files_at(&repo, &[path])?, &[])?;
            left.retain(|status| status != conflict);
            assert_eq!(statuses(&repo)?, left, "{conflict}, {script}");
        }

        let (_dir, repo) = conflict_repo()?;
        discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
        Ok(())
    })
}

#[test]
fn discards_every_kind_of_conflict_gix_finds() -> Result<()> {
    discard_every_kind_of_conflict("files")
}

#[test]
fn discards_every_kind_of_conflict_git_finds() -> Result<()> {
    discard_every_kind_of_conflict("reftable")
}

const DIRECTORY: &str = "mkdir d; seq 9 > d/f; git add d; git commit -qm d; ";

/// A file committed with the accent of its `é` as a character of its own, as Linux may have
/// it, where git on macOS gives an accented name as one.
const DECOMPOSED: &str = "\
    N=$(printf 'e\\314\\201'); raw() { git -c core.precomposeunicode=false \"$@\"; }; \
    git config core.precomposeunicode true; seq 9 > $N; raw add .; git commit -qm n; ";

#[test]
fn discards_names_with_decomposed_accents() -> Result<()> {
    if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
        return Ok(());
    }
    let conflict = "git checkout -qb theirs; echo 1 >> $N; git commit -qam 1; \
                    git checkout -q main; echo 2 >> $N; git commit -qam 2; git merge theirs";
    // With what is left where only the unstaged changes are discarded, unless that is refused.
    let cases = [
        ("echo 1 >> $N", Some("")),
        ("rm $N", Some("")),
        ("echo 1 >> $N; raw add -u", Some("M  e\u{301}")),
        ("raw rm -q $N", Some("D  e\u{301}")),
        ("raw rm -q --cached $N", Some("D  e\u{301}")),
        ("raw mv $N z", Some("R  z")),
        ("raw mv x a$N; raw add .", Some("R  ae\u{301}")),
        (conflict, None),
    ];
    check_each(cases, |(changed, left)| {
        for ref_format in ["files", "reftable"] {
            let script = format!("{DECOMPOSED}{changed}; echo 2 >> y");
            let (_dir, repo) = repo_stored_in(ref_format, &script)?;
            let files = repo.working_tree().status(50)?;
            if let Some(left) = left {
                discard(&repo, Discards::Unstaged, &files, &[])?;
                assert_eq!(statuses(&repo)?.join(""), left, "{script}");
            } else {
                refusal(&repo, Discards::Unstaged, &files).context(script.clone())?;
            }
            discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
            assert_eq!(statuses(&repo)?, [""; 0], "{script}");
        }
        Ok(())
    })
}

#[test]
fn deletes_no_tracked_files_for_how_their_directorys_accents_are_encoded() -> Result<()> {
    if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
        return Ok(());
    }
    let directory = "raw rm -qr $N; mkdir $N; seq 9 > $N/f; raw add .; git commit -qm d; \
                     git config status.showUntrackedFiles normal; ";
    for changed in ["true", "echo 1 >> $N/f", "git init -q $N/nested"] {
        for ref_format in ["files", "reftable"] {
            let script = format!("{DECOMPOSED}{directory}{changed}");
            let (dir, repo) = repo_stored_in(ref_format, &script)?;
            let (untracked, tracked): (Vec<File>, Vec<File>) = repo
                .working_tree()
                .status(50)?
                .into_iter()
                .partition(File::is_untracked);
            assert_eq!(untracked.len(), 1, "{script}");
            if untracked[0].path == "\u{e9}" {
                refusal(&repo, Discards::All, &untracked).context(script.clone())?;
            } else {
                discard(&repo, Discards::All, &untracked, &[])?;
            }
            assert!(dir.path().join("e\u{301}/f").exists(), "{script}");
            discard(&repo, Discards::All, &tracked, &[])?;
            assert!(
                repo.working_tree()
                    .status(50)?
                    .iter()
                    .all(File::is_untracked),
                "{script}"
            );
        }
    }
    Ok(())
}

#[test]
fn resets_a_submodule_whose_name_has_decomposed_accents() -> Result<()> {
    if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
        return Ok(());
    }
    let (dir, repo) = repo_after(
        "N=$(printf 'e\\314\\201'); git config core.precomposeunicode false; \
         git -c protocol.file.allow=always submodule --quiet add \"$PWD\" $N; \
         git commit -qm sub; git config core.precomposeunicode true; echo 2 >> $N/x",
    )?;
    assert_eq!(statuses(&repo)?, [" M e\u{301}"]);
    repo.submodules().reset("e\u{301}".into())?;
    assert_eq!(statuses(&repo)?, [""; 0]);
    let stash = git(&dir.path().join("e\u{301}"), &["stash", "list"])?;
    assert_eq!(stash.lines().count(), 1);
    Ok(())
}

#[test]
fn discards_a_repository_in_place_of_an_accented_file() -> Result<()> {
    if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
        return Ok(());
    }
    for committed in [
        "N=$(printf '\\303\\251'); seq 9 > $N; git add .; git commit -qm n; ",
        DECOMPOSED,
    ] {
        let (dir, repo) = repo_after(&format!(
            "{committed} rm $N; git init -q $N; git -C $N commit -q --allow-empty -m 1"
        ))?;
        let mut files = repo.working_tree().status(50)?;
        files.retain(File::is_untracked);
        assert_eq!(files.len(), 1);
        discard(&repo, Discards::All, &files, &[])?;
        assert!(!dir.path().join("\u{e9}").exists());
    }
    Ok(())
}

#[test]
fn discards_outside_a_sparse_checkout() -> Result<()> {
    let sparse = "mkdir in out; seq 3 > in/a; seq 3 > out/b; seq 3 > out/c; git add .; \
                  git commit -qm sparse; git sparse-checkout set in; mkdir -p out; ";
    let cases = [
        ("echo 1 > out/n; git add --sparse out/n", "A  out/n"),
        (
            "echo 1 > out/n; git add --sparse out/n; rm out/n",
            "A  out/n",
        ),
        ("echo 1 > out/n", ""),
        ("git rm -q --sparse --cached out/b", "D  out/b"),
        ("echo 1 > out/c; git add --sparse out/c", "M  out/c"),
        (
            "echo 1 > out/c; git update-index --no-skip-worktree out/c",
            "",
        ),
    ];
    check_each(cases, |(changed, left)| {
        for ref_format in ["files", "reftable"] {
            let script = format!("{sparse}{changed}; echo 2 >> x");
            let (dir, repo) = repo_stored_in(ref_format, &script)?;
            discard(
                &repo,
                Discards::Unstaged,
                &repo.working_tree().status(50)?,
                &[],
            )?;
            assert_eq!(statuses(&repo)?.concat(), left, "{script}");
            discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
            assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
            let skipped = repo.reading(["ls-files", "-t", "out/b"]).stdout()?;
            assert_eq!(skipped.as_bstr(), "S out/b\n", "{script}");
            assert!(!dir.path().join("out/b").exists(), "{script}");
        }
        Ok(())
    })
}

#[test]
fn discards_a_new_submodule_beside_an_edited_gitmodules() -> Result<()> {
    let (_dir, repo) = repo_after(&format!(
        "{ADD_SUBMODULE} git commit -qm lib; git -c protocol.file.allow=always submodule \
         --quiet add \"$PWD\" new; git reset -q .gitmodules"
    ))?;
    assert_eq!(statuses(&repo)?, [" M .gitmodules", "A  new"]);
    discard(&repo, Discards::All, &files_at(&repo, &["new"])?, &[])?;
    assert_eq!(statuses(&repo)?, [" M .gitmodules"]);
    Ok(())
}

#[test]
fn discards_only_the_file_that_replaced_a_directory() -> Result<()> {
    let scripts = [
        "git rm -qr d; echo 1 > d; git add d",
        "git rm -qr d; echo 1 > d; git add d; echo 2 >> d",
        "git rm -qr d; echo 1 > d; git add d; rm d",
        "git rm -qr d; git mv x d",
    ];
    for ref_format in ["files", "reftable"] {
        for (name, left) in [(Some("d"), &["D  d/f", "D  d/g"][..]), (None, &[])] {
            let before = "mkdir d; echo f > d/f; echo g > d/g";
            let (_dir, repo) = repo_with_each(ref_format, before, &scripts)?;
            for (directory, files) in files_in_each(&repo, scripts.len())?.iter().enumerate() {
                let mut files = files.clone();
                if let Some(name) = name {
                    files.retain(|file| file.path == format!("{directory}/{name}"));
                }
                discard(&repo, Discards::All, &files, &[])?;
            }
            assert_eq!(statuses_in_each(&repo, scripts.len())?, [left; 4]);
        }
    }
    Ok(())
}

#[test]
fn restores_nothing_in_place_of_a_link_to_a_directory() -> Result<()> {
    let (dir, repo) = repo_after(&format!("{DIRECTORY} git mv d e; ln -s e d"))?;
    discard(&repo, Discards::All, &files_at(&repo, &["e/f"])?, &[])?;
    assert_eq!(statuses(&repo)?, [" D d/f", "?? d"]);
    assert!(dir.path().join("d").is_symlink());

    for in_its_place in ["mkdir e; ln -s e d", "mkdir e; echo mine > e/f; ln -s e d"] {
        let (_dir, repo) = repo_after(&format!("{DIRECTORY} rm -r d; {in_its_place}"))?;
        for discards in [Discards::All, Discards::Unstaged] {
            let files = files_at(&repo, &["d/f"])?;
            assert_eq!(files.len(), 1);
            refusal(&repo, discards, &files)?;
        }
        discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new());
    }
    Ok(())
}

#[test]
fn restores_only_what_is_still_there_to_restore() -> Result<()> {
    for (script, status) in [
        ("git rm -q y", "D  y"),
        ("echo 2 >> y; git add y", "M  y"),
        ("echo 2 >> y", " M y"),
    ] {
        let (dir, repo) = repo_after(&format!("{script}; echo 1 > new"))?;
        let files = repo.working_tree().status(50)?;
        assert_eq!(statuses(&repo)?, [status, "?? new"]);
        git(dir.path(), &["rm", "-q", "-f", "--ignore-unmatch", "y"])?;
        git(dir.path(), &["commit", "-q", "-m", "removed"])?;
        let discarded = discard(&repo, Discards::All, &files, &[]);
        assert_eq!(discarded.is_ok(), status == "D  y", "{discarded:?}");
    }
    Ok(())
}

#[test]
fn deletes_nothing_through_a_link_to_a_directory() -> Result<()> {
    for discards in [Discards::All, Discards::Unstaged] {
        let (dir, repo) = repo_after("mkdir d; echo 1 > d/new")?;
        let files = repo.working_tree().status(50)?;
        let path = dir.path();
        std::fs::rename(path.join("d"), path.join("e"))?;
        std::os::unix::fs::symlink("e", path.join("d"))?;
        discard(&repo, discards, &files, &["d"])?;
        assert_eq!(read(&dir, "e/new")?, "1\n");
    }
    Ok(())
}

#[test]
fn restores_files_renamed_to_another_spelling() -> Result<()> {
    for script in [
        "git mv x X",
        "git mv x X; echo 2 >> X",
        "ln -s y link; git add link; git commit -qm link; git mv link LINK",
        "mkdir d; seq 9 > d/f; git add d; git commit -qm d; git mv d e; git mv e D",
    ] {
        let (dir, repo) = repo_after(script)?;
        if !dir.path().join("Y").exists() {
            return Ok(());
        }
        assert_eq!(repo.working_tree().status(50)?.len(), 1, "{script}");
        discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
    }
    // `é` as one character in the index, and as two on disk.
    let (_dir, repo) = repo_after("rm x; mkdir x; echo 1 > \"$(printf 'x/e\\314\\201')\"")?;
    discard(&repo, Discards::All, &repo.working_tree().status(50)?, &[])?;
    assert_eq!(statuses(&repo)?, Vec::<String>::new());
    Ok(())
}

/// What discarding everything would lose.
fn losses(repo: &Repo) -> Result<Vec<DiscardLoss>> {
    let plan = repo
        .discard()
        .plan(Discards::All, &repo.working_tree().status(50)?, &[])?;
    Ok(plan.losses)
}

/// What discarding everything loses, the repository and `script` as `repo_after` has them.
fn losses_after(script: &str) -> Result<Vec<DiscardLoss>> {
    let (dir, repo) = repo_after(script)?;
    let losses = losses(&repo)?;
    discard(
        &repo,
        Discards::All,
        &repo.working_tree().status(50)?,
        &["."],
    )?;
    assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
    assert_eq!(read(&dir, "x")?, "x\none\ntwo\nthree\n");
    Ok(losses)
}

#[test]
fn finds_the_histories_a_discard_would_lose() -> Result<()> {
    for (script, lost) in [
        ("git init -q nested; echo 1 > nested/new", &["nested"][..]),
        (
            "mkdir -p in/apart; git init -q in/side; \
             git init -q --separate-git-dir=in/apart/dir in/apart",
            &["in/apart/dir", "in/side"],
        ),
        (
            "git init -q --separate-git-dir=store nested; git -C nested commit -q \
             --allow-empty -m only",
            &["store"],
        ),
        ("git clone -q --bare . bare", &["bare"]),
        (
            "git clone -q --bare . all/bare; git -C all/bare worktree add -q ../tree",
            &["all/bare"],
        ),
        (
            "rm x; git init -q x; git -C x commit -q --allow-empty -m 1",
            &["x"],
        ),
    ] {
        let histories: Vec<String> = losses_after(script)?
            .into_iter()
            .filter_map(|loss| match loss {
                DiscardLoss::History(path) => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(histories, lost, "{script}");
    }
    Ok(())
}

#[test]
fn finds_what_is_lost_of_an_untracked_directory_listed_as_a_whole() -> Result<()> {
    let lost = losses_after(
        "git config status.showUntrackedFiles normal; echo .env > .git/info/exclude; \
         mkdir d; echo 1 > d/.env; echo 1 > d/new; \
         mkdir e; echo 1 > e/new",
    )?;
    assert_eq!(lost, [DiscardLoss::Ignored(vec!["d/.env".into()])]);
    let lost = losses_after(
        "git config status.showUntrackedFiles normal; git clone -q --bare . d/bare; \
         echo nested > .git/info/exclude; mkdir e; echo 1 > e/new; git init -q e/nested",
    )?;
    assert!(lost.contains(&DiscardLoss::History("d/bare".into())));
    assert!(lost.contains(&DiscardLoss::History("e/nested".into())));
    Ok(())
}

#[test]
fn deletes_no_directory_that_was_listed_as_a_file() -> Result<()> {
    let (dir, repo) = repo_after("echo 1 > new")?;
    let files = repo.working_tree().status(50)?;
    std::fs::remove_file(dir.path().join("new"))?;
    std::fs::create_dir(dir.path().join("new"))?;
    std::fs::write(dir.path().join("new/mine"), "mine\n")?;
    assert!(discard(&repo, Discards::All, &files, &[]).is_err());
    assert_eq!(read(&dir, "new/mine")?, "mine\n");
    Ok(())
}

/// A linked worktree of another repository, whose git dir is elsewhere.
const FOREIGN: &str = "git clone -q . .git/other; git -C .git/other worktree add -q --detach \
                       \"$PWD/foreign\"; ";

#[test]
fn finds_what_is_lost_of_a_worktree_with_its_git_dir_elsewhere() -> Result<()> {
    let foreign = || "foreign".to_owned();
    let cases = [
        ("", vec![]),
        (
            "git -C foreign checkout -q --orphan empty",
            vec![DiscardLoss::Changes(foreign())],
        ),
        (
            "echo 1 > foreign/new",
            vec![DiscardLoss::Changes(foreign())],
        ),
        (
            "git -C foreign commit -q --allow-empty -m only",
            vec![DiscardLoss::Commits(foreign())],
        ),
        (
            "git -C foreign checkout -q -b topic; git -C foreign commit -q --allow-empty -m 1",
            vec![],
        ),
        (
            "echo .env > .git/other/.git/info/exclude; echo 1 > foreign/.env",
            vec![],
        ),
        (
            "git -C foreign -c protocol.file.allow=always submodule --quiet add \"$PWD\" lib; \
             git -C foreign checkout -q -b topic; git -C foreign commit -qm lib",
            vec![DiscardLoss::Submodules(foreign())],
        ),
    ];
    check_each(cases, |(script, lost)| {
        assert_eq!(
            losses_after(&format!("{FOREIGN}{script}"))?,
            lost,
            "{script}"
        );
        Ok(())
    })
}

#[test]
fn finds_what_removing_a_worktree_would_lose() -> Result<()> {
    let (dir, repo) = repo_after(
        "git worktree add -q linked; git worktree add -q --detach alone; \
         git -C alone commit -q --allow-empty -m only; echo 1 > alone/new",
    )?;
    let at = |name: &str| repo.workdir.join(name);
    std::fs::write(dir.path().join(".git/info/exclude"), ".env\n")?;
    std::fs::write(at("linked/.env"), "secret\n")?;
    assert_eq!(repo.worktrees().losses(&at("linked"))?, []);
    repo.worktrees().remove(&at("linked"), &[])?;
    assert!(!at("linked").exists());

    let commits = DiscardLoss::Commits("alone".into());
    assert_eq!(
        repo.worktrees().losses(&at("alone"))?,
        [commits.clone(), DiscardLoss::Changes("alone".into())]
    );
    for found_before in [
        &[][..],
        std::slice::from_ref(&commits),
        &[DiscardLoss::Ignored(Vec::new())],
    ] {
        assert!(repo.worktrees().remove(&at("alone"), found_before).is_err());
        assert!(at("alone/new").exists(), "made since they were found");
    }
    std::fs::remove_dir_all(at("alone"))?;
    let losses = repo.worktrees().losses(&at("alone"))?;
    assert_eq!(losses, [commits]);
    repo.worktrees().remove(&at("alone"), &losses)?;
    let worktrees = git(dir.path(), &["worktree", "list"])?;
    assert_eq!(worktrees.lines().count(), 1);
    Ok(())
}

#[test]
fn removes_a_worktree_with_a_submodule_checked_out() -> Result<()> {
    let (dir, repo) = repo_after(&format!(
        "{ADD_SUBMODULE} git commit -qm lib; git worktree add -q linked; \
         git -C lib worktree add -q --detach ../linked/lib"
    ))?;
    let linked = repo.workdir.join("linked");
    assert!(linked.join("lib/x").exists());
    assert_eq!(repo.worktrees().losses(&linked)?, []);
    std::fs::write(linked.join("x"), "changed since\n")?;
    assert!(repo.worktrees().remove(&linked, &[]).is_err());
    assert_eq!(read(&dir, "linked/x")?, "changed since\n");
    git(&linked, &["checkout", "-q", "x"])?;
    repo.worktrees().remove(&linked, &[])?;
    assert!(!linked.exists());
    Ok(())
}

#[test]
fn removes_a_worktree_with_a_colon_in_its_path() -> Result<()> {
    let (_dir, repo) = repo_after("git worktree add -q a:b/linked")?;
    let linked = repo.workdir.join("a:b/linked");
    assert_eq!(repo.worktrees().losses(&linked)?, []);
    repo.worktrees().remove(&linked, &[])?;
    assert!(!linked.exists());
    Ok(())
}

#[test]
fn keeps_a_removed_submodules_history() -> Result<()> {
    let lost = losses_after(&format!(
        "{ADD_SUBMODULE}; git commit -qm lib; git -C lib commit -q --allow-empty -m only; \
         git rm -q --cached lib .gitmodules; rm .gitmodules; git commit -qm removed",
    ))?;
    assert_eq!(lost, []);
    Ok(())
}

#[test]
fn discards_nothing_when_it_cant_tell_what_would_be_lost() -> Result<()> {
    let (dir, repo) = repo_after(&format!(
        "{FOREIGN} echo 2 >> x; echo 1 > new; \
         echo unreadable > .git/other/.git/worktrees/foreign/index"
    ))?;
    assert!(losses(&repo).is_err());
    assert_eq!(statuses(&repo)?, [" M x", "?? foreign", "?? new"]);
    assert!(dir.path().join("foreign/x").exists());
    Ok(())
}

const ADD_SUBMODULE: &str =
    "git -c protocol.file.allow=always submodule --quiet add \"$PWD\" lib; ";

#[test]
fn resets_a_submodule_not_checked_out_without_stashing_around_it() -> Result<()> {
    let (dir, repo) = repo_after(&format!(
        "{ADD_SUBMODULE} git commit -qm lib; git submodule --quiet deinit -f lib; echo 2 >> x"
    ))?;
    assert_eq!(std::fs::read_dir(dir.path().join("lib"))?.count(), 0);
    // What git then does of the submodule's URL doesn't matter here.
    drop(repo.submodules().reset(b"lib".as_bstr()));
    assert_eq!(git(dir.path(), &["stash", "list"])?, "");
    assert!(statuses(&repo)?.contains(&" M x".to_owned()));
    Ok(())
}

#[test]
fn resets_a_new_submodule_to_what_is_staged() -> Result<()> {
    let (dir, repo) = repo_after(&format!("{ADD_SUBMODULE} echo 2 >> lib/x"))?;
    assert_eq!(statuses(&repo)?, ["A  .gitmodules", "AM lib"]);
    repo.submodules().reset(b"lib".as_bstr())?;
    assert_eq!(statuses(&repo)?, ["A  .gitmodules", "A  lib"]);
    let stash = git(&dir.path().join("lib"), &["stash", "list"])?;
    assert_eq!(stash.lines().count(), 1);
    Ok(())
}
