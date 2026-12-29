//! Interactive rebases run with the built poorgit as their sequence editor, as the app runs
//! them.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use poorgit_git::{
    AuthorChange, CommitStatus, DiscardLoss, GitCommand, Operation, OperationStep, PatchOp,
    PatchStep, PatchText, Ran, RebaseOnto, RebaseStop, Repo, TodoChange, TodoCommand, TodoEdit,
    amended_versions, stopped_for_conflicts,
    test_support::{
        ISOLATED, check_each, git, isolate, more_paths_than_one_command_takes, open_repo,
        seed_repo, write_executable,
    },
    undo,
};
use pretty_assertions::assert_eq;

const POORGIT: &str = env!("CARGO_BIN_EXE_poorgit");

fn run(mut command: GitCommand) -> Result<()> {
    command
        .env
        .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
    command.run()
}

/// A repository whose `file` gains a line per commit, `one` to `four`, oldest first.
fn four_commits() -> Result<(tempfile::TempDir, Repo, Vec<String>)> {
    let dir = seed_repo("rebase:four_commits", |path| {
        git(path, &["init", "-q", "-b", "main"])?;
        let mut content = String::new();
        for line in ["one", "two", "three", "four"] {
            content.push_str(line);
            content.push('\n');
            std::fs::write(path.join("file"), &content)?;
            git(path, &["add", "file"])?;
            git(path, &["commit", "-q", "-m", line])?;
        }
        Ok(())
    })?;
    let repo = open_repo(dir.path())?;
    let hashes = repo
        .history()
        .commits(&repo.refs()?, 10, &[])?
        .into_iter()
        .map(|commit| commit.hash)
        .collect();
    Ok((dir, repo, hashes))
}

fn subjects(dir: &Path) -> Result<String> {
    let repo = open_repo(dir)?;
    let mut out = String::new();
    for commit in repo.history().commits(&repo.refs()?, 100, &[])? {
        out.push_str(&commit.subject);
        out.push('\n');
    }
    Ok(out)
}

#[test]
fn drops_a_commit() -> Result<()> {
    let (dir, repo, hashes) = four_commits()?;
    // `file` gains a line per commit, so only the last can be dropped without conflicts.
    let edit = TodoEdit::Change(vec![TodoChange::new(&hashes[0], TodoCommand::Drop)]);
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[1]), &edit)?)?;
    assert_eq!(subjects(dir.path())?, "three\ntwo\none\n");
    assert_eq!(repo.operation().current(), None);
    Ok(())
}

#[test]
fn squashes_and_fixes_up_keeping_the_messages_git_suggests() -> Result<()> {
    let (dir, repo, hashes) = four_commits()?;
    let edit = TodoEdit::Change(vec![
        TodoChange::new(&hashes[0], TodoCommand::Fixup),
        TodoChange::new(&hashes[1], TodoCommand::Squash),
    ]);
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[3]), &edit)?)?;
    assert_eq!(subjects(dir.path())?, "two\none\n");
    assert_eq!(
        git(dir.path(), &["log", "-1", "--format=%B"])?,
        "two\n\nthree\n\n",
        "the squash's message joined on, the fixup's left out"
    );
    Ok(())
}

#[test]
fn fixes_up_with_the_fixups_message() -> Result<()> {
    let (dir, repo, hashes) = four_commits()?;
    let edit = TodoEdit::Change(vec![TodoChange {
        flag: "-C".into(),
        ..TodoChange::new(&hashes[0], TodoCommand::Fixup)
    }]);
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[2]), &edit)?)?;
    assert_eq!(subjects(dir.path())?, "four\ntwo\none\n");
    Ok(())
}

#[test]
fn stops_to_edit_lists_the_todos_and_continues() -> Result<()> {
    let (dir, repo, hashes) = four_commits()?;
    let edit = TodoEdit::Change(vec![TodoChange::new(&hashes[2], TodoCommand::Edit)]);
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[3]), &edit)?)?;
    assert_eq!(repo.operation().current(), Some(Operation::Rebase));
    assert_eq!(repo.rebase().branch().as_deref(), Some("main"));
    let todos: Vec<(String, Option<TodoCommand>, CommitStatus)> = repo
        .rebase()
        .commits()?
        .into_iter()
        .map(|commit| {
            (
                commit.subject,
                commit.action.map(|action| action.command),
                commit.status,
            )
        })
        .collect();
    assert_eq!(
        todos,
        [
            (
                "four".into(),
                Some(TodoCommand::Pick),
                CommitStatus::Rebasing
            ),
            (
                "three".into(),
                Some(TodoCommand::Pick),
                CommitStatus::Rebasing
            ),
        ],
        "the commit stopped at isn't a todo, nor a conflict"
    );
    repo.rebase()
        .change_todos(&[TodoChange::new(&hashes[0], TodoCommand::Drop)])?;
    run(repo
        .operation()
        .command(Operation::Rebase, OperationStep::Continue))?;
    assert_eq!(repo.operation().current(), None);
    assert_eq!(subjects(dir.path())?, "three\ntwo\none\n");
    Ok(())
}

#[test]
fn stops_for_conflicts_naming_the_commit_and_aborts() -> Result<()> {
    let (dir, repo, hashes) = four_commits()?;
    let edit = TodoEdit::Change(vec![TodoChange::new(&hashes[1], TodoCommand::Drop)]);
    let error = run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[2]), &edit)?)
    .err()
    .map(|error| format!("{error:#}"))
    .unwrap_or_default();
    assert!(stopped_for_conflicts(&error), "{error}");
    let commits: Vec<(String, CommitStatus)> = repo
        .rebase()
        .commits()?
        .into_iter()
        .map(|commit| (commit.subject, commit.status))
        .collect();
    assert_eq!(commits, [("four".into(), CommitStatus::Conflicted)]);
    run(repo
        .operation()
        .command(Operation::Rebase, OperationStep::Abort))?;
    assert_eq!(repo.operation().current(), None);
    assert_eq!(subjects(dir.path())?, "four\nthree\ntwo\none\n");
    Ok(())
}

#[test]
fn rebases_from_the_root_to_edit_the_first_commit() -> Result<()> {
    let (dir, repo, _) = four_commits()?;
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), None, &TodoEdit::Break(Vec::new()))?)?;
    assert_eq!(repo.operation().current(), Some(Operation::Rebase));
    assert_eq!(repo.rebase().commits()?.len(), 4);
    run(repo
        .operation()
        .command(Operation::Rebase, OperationStep::Continue))?;
    assert_eq!(subjects(dir.path())?, "four\nthree\ntwo\none\n");
    Ok(())
}

/// A repository whose commits `a` to `d`, oldest first, each add a file of their own, so that
/// they can be reordered.
fn independent_commits() -> Result<(tempfile::TempDir, Repo, Vec<String>)> {
    let dir = seed_repo("rebase:independent_commits", |path| {
        git(path, &["init", "-q", "-b", "main"])?;
        for name in ["a", "b", "c", "d"] {
            std::fs::write(path.join(name), format!("{name}\n"))?;
            git(path, &["add", name])?;
            git(path, &["commit", "-q", "-m", name])?;
        }
        Ok(())
    })?;
    let repo = open_repo(dir.path())?;
    let hashes = repo
        .history()
        .commits(&repo.refs()?, 10, &[])?
        .into_iter()
        .map(|commit| commit.hash)
        .collect();
    Ok((dir, repo, hashes))
}

#[test]
fn moves_a_commit_down_and_up() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    // Down: `d` goes first of the todos from `b`.
    let edit = TodoEdit::MoveCommits {
        hashes: vec![hashes[0].clone()],
        after: None,
        refs_after: Vec::new(),
    };
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[2]), &edit)?)?;
    assert_eq!(subjects(dir.path())?, "c\nd\nb\na\n");
    // Up: `d`, now second, goes after `c`, now first, among the todos from `b`.
    let moved = git(dir.path(), &["log", "--format=%H"])?;
    let moved: Vec<&str> = moved.lines().collect();
    let edit = TodoEdit::MoveCommits {
        hashes: vec![moved[1].to_owned()],
        after: Some(moved[0].to_owned()),
        refs_after: Vec::new(),
    };
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(moved[2]), &edit)?)?;
    assert_eq!(subjects(dir.path())?, "d\nc\nb\na\n");
    Ok(())
}

#[test]
fn moves_a_commit_into_the_end_of_a_stacked_branch() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    git(dir.path(), &["config", "rebase.updateRefs", "true"])?;
    git(dir.path(), &["branch", "lower", &hashes[2]])?;
    assert!(
        !repo.rebase().updates_refs(),
        "read as the repository is opened"
    );
    let repo = open_repo(dir.path())?;
    assert!(repo.rebase().updates_refs());
    // `c`, just above `lower`'s head `b`, joins `lower`, which then points at it.
    let edit = TodoEdit::MoveCommits {
        hashes: vec![hashes[1].clone()],
        after: Some(hashes[2].clone()),
        refs_after: vec!["refs/heads/lower".into()],
    };
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[3]), &edit)?)?;
    assert_eq!(subjects(dir.path())?, "d\nc\nb\na\n");
    assert_eq!(
        git(dir.path(), &["log", "--format=%s", "-1", "lower"])?,
        "c\n"
    );
    Ok(())
}

#[test]
fn sets_the_author_of_a_range_of_commits_by_stopping_at_each() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    // `b` and `c`, oldest first, as the app gives them.
    let range = [hashes[2].clone(), hashes[1].clone()];
    let stop_at_each = TodoEdit::Change(
        range
            .iter()
            .map(|hash| TodoChange::new(hash, TodoCommand::Edit))
            .collect(),
    );
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[3]), &stop_at_each)?)?;
    let author = AuthorChange::Set("Someone <someone@example.com>".into());
    for hash in &range {
        run(repo.commits().amend_attribute_command(hash, &author)?)?;
        run(repo
            .operation()
            .command(Operation::Rebase, OperationStep::Continue))?;
    }
    assert_eq!(subjects(dir.path())?, "d\nc\nb\na\n");
    assert_eq!(
        git(dir.path(), &["log", "--format=%an"])?,
        "poorgit\nSomeone\nSomeone\npoorgit\n"
    );
    Ok(())
}

#[test]
fn squashes_fixup_and_amend_commits_into_theirs() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    std::fs::write(dir.path().join("c"), "c fixed\n")?;
    git(dir.path(), &["add", "c"])?;
    run(repo.commits().fixup_command(&hashes[1]))?;
    run(repo
        .commits()
        .amend_commit_command(&hashes[2], "b reworded", "why", false)?)?;
    assert_eq!(subjects(dir.path())?, "amend! b\nfixup! c\nd\nc\nb\na\n");
    run(repo.rebase().autosquash_command(Some(&hashes[3])))?;
    assert_eq!(subjects(dir.path())?, "d\nc\nb reworded\na\n");
    assert_eq!(
        git(dir.path(), &["log", "-1", "--format=%B", "HEAD~2"])?,
        "b reworded\n\nwhy\n\n"
    );
    assert_eq!(git(dir.path(), &["show", "HEAD~1:c"])?, "c fixed\n");
    assert_eq!(repo.history().message(&hashes[0])?, "d");
    Ok(())
}

#[test]
fn deletes_an_update_ref_leaving_its_branch_where_it_was() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    git(dir.path(), &["config", "rebase.updateRefs", "true"])?;
    git(dir.path(), &["branch", "lower", &hashes[2]])?;
    let edit = TodoEdit::Change(vec![TodoChange::new(&hashes[2], TodoCommand::Edit)]);
    run(repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&hashes[3]), &edit)?)?;
    let todos: Vec<String> = repo
        .rebase()
        .commits()?
        .into_iter()
        .map(|commit| commit.subject)
        .collect();
    assert_eq!(todos, ["d", "c", "refs/heads/lower"]);
    run(repo.commits().reword_head_command("b reworded", ""))?;
    let lower = ["refs/heads/lower".to_owned()];
    run(repo
        .rebase()
        .delete_update_ref_todos_command(POORGIT.as_ref(), &lower, &[])?)?;
    assert_eq!(repo.rebase().commits()?.len(), 2);
    run(repo
        .operation()
        .command(Operation::Rebase, OperationStep::Continue))?;
    assert_eq!(subjects(dir.path())?, "d\nc\nb reworded\na\n");
    assert_eq!(git(dir.path(), &["rev-parse", "lower"])?.trim(), hashes[2]);
    Ok(())
}

fn run_steps(repo: &Repo, steps: &[PatchStep]) -> Result<Vec<PatchStep>> {
    isolate();
    let mut left = steps.to_vec();
    repo.patches()
        .run_steps(|| Ok(POORGIT.as_ref()), &mut left)?;
    Ok(left)
}

/// `b`'s own diff, the patch built of it whole.
fn patch_of(dir: &Path, hash: &str) -> Result<String> {
    git(dir, &["diff", "--no-color", &format!("{hash}^"), hash])
}

fn edit_at(hash: &str) -> TodoEdit {
    TodoEdit::Change(vec![TodoChange::new(hash, TodoCommand::Edit)])
}

fn files_of(dir: &Path, commit: &str) -> Result<String> {
    git(dir, &["show", "--format=", "--name-only", commit])
}

#[test]
fn takes_a_patch_out_of_its_commit() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    let patch = patch_of(dir.path(), &hashes[2])?;
    let left = run_steps(
        &repo,
        &[
            PatchStep::Rebase {
                stop: RebaseStop {
                    base: Some(hashes[3].clone()),
                    edit: edit_at(&hashes[2]),
                },
                keep_emptied: false,
            },
            PatchStep::Apply {
                patch: PatchText::Text(patch),
                reverse: true,
            },
            PatchStep::AmendHead,
            PatchStep::Continue,
        ],
    )?;
    assert_eq!(left, []);
    assert_eq!(subjects(dir.path())?, "d\nc\nb\na\n");
    assert_eq!(files_of(dir.path(), "HEAD~2")?, "", "b is left empty");
    assert!(!dir.path().join("b").exists());
    Ok(())
}

/// The steps that take `b`'s patch out of it, and the diff they take it out of for later.
fn take_b_out(dir: &Path, hashes: &[String]) -> Result<Vec<PatchStep>> {
    Ok(vec![
        PatchStep::Rebase {
            stop: RebaseStop {
                base: Some(hashes[3].clone()),
                edit: edit_at(&hashes[2]),
            },
            keep_emptied: false,
        },
        PatchStep::Apply {
            patch: PatchText::Text(patch_of(dir, &hashes[2])?),
            reverse: true,
        },
        PatchStep::AmendHead,
        PatchStep::TakeDiffTo(hashes[2].clone()),
    ])
}

#[test]
fn moves_a_patch_into_a_new_commit_after_its_own() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    let mut steps = take_b_out(dir.path(), &hashes)?;
    steps.extend([
        PatchStep::Apply {
            patch: PatchText::Taken,
            reverse: false,
        },
        PatchStep::Commit {
            summary: "b moved".into(),
            description: String::new(),
        },
        PatchStep::Continue,
    ]);
    assert_eq!(run_steps(&repo, &steps)?, []);
    assert_eq!(subjects(dir.path())?, "d\nc\nb moved\nb\na\n");
    assert_eq!(files_of(dir.path(), "HEAD~2")?, "b\n");
    Ok(())
}

#[test]
fn moves_a_patch_into_the_index() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    let mut steps = take_b_out(dir.path(), &hashes)?;
    steps.extend([
        PatchStep::Continue,
        PatchStep::Apply {
            patch: PatchText::Taken,
            reverse: false,
        },
    ]);
    assert_eq!(run_steps(&repo, &steps)?, []);
    assert_eq!(git(dir.path(), &["status", "--short"])?, "A  b\n");
    Ok(())
}

#[test]
fn moves_a_patch_into_the_index_popping_only_what_it_stashed() -> Result<()> {
    for (changed, status) in [(false, "A  b\n"), (true, " M a\nA  b\n")] {
        let (dir, repo, hashes) = independent_commits()?;
        let path = dir.path();
        write(path, &[("c", "stashed earlier\n")])?;
        git(path, &["stash", "push", "-q", "-m", "earlier"])?;
        if changed {
            write(path, &[("a", "changed\n")])?;
        }
        let patch = patch_of(path, &hashes[2])?;
        let steps = PatchOp::IntoIndex(stop_at(&hashes[2])).steps(&hashes[2], patch.clone(), patch);
        assert_eq!(run_steps(&repo, &steps)?, []);
        assert_eq!(git(path, &["status", "--short"])?, status);
        assert_eq!(
            git(path, &["stash", "list", "--format=%gs"])?,
            "On main: earlier\n"
        );
    }
    Ok(())
}

#[test]
fn pops_what_a_patchs_move_stashed_though_more_was_stashed_at_its_conflicts() -> Result<()> {
    let (dir, repo, hashes) = four_commits()?;
    let path = dir.path();
    let changed = "one\ntwo\nthree\nfour\nchanged\n";
    write(path, &[("file", changed)])?;
    let conflicting = PatchStep::Apply {
        patch: PatchText::Text(patch_of(path, &hashes[1])?),
        reverse: true,
    };
    let steps = [
        PatchStep::Stash("stash".into()),
        conflicting,
        PatchStep::StashPop(None),
    ];
    let left = run_steps(&repo, &steps)?;
    assert_eq!(left.len(), 1, "stopped for conflicts");
    git(path, &["reset", "-q", "--hard"])?;
    write(path, &[("file", "stashed since\n")])?;
    git(path, &["stash", "push", "-q", "-m", "since"])?;
    assert_eq!(run_steps(&repo, &left)?, []);
    assert_eq!(std::fs::read_to_string(path.join("file"))?, changed);
    assert_eq!(
        git(path, &["stash", "list", "--format=%gs"])?,
        "On main: since\n"
    );
    Ok(())
}

#[test]
fn moves_a_patch_into_a_commit_before_its_own_through_a_copy() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    let patch = patch_of(dir.path(), &hashes[1])?;
    let left = run_steps(
        &repo,
        &[
            PatchStep::Rebase {
                stop: RebaseStop {
                    base: Some(hashes[3].clone()),
                    edit: edit_at(&hashes[2]),
                },
                keep_emptied: true,
            },
            PatchStep::PickCopyWithPatch {
                hash: hashes[1].clone(),
                patch: patch.clone(),
            },
            PatchStep::Apply {
                patch: PatchText::Text(patch),
                reverse: false,
            },
            PatchStep::Commit {
                summary: "c first".into(),
                description: String::new(),
            },
            PatchStep::Continue,
        ],
    )?;
    assert_eq!(left, []);
    assert_eq!(subjects(dir.path())?, "d\nc\nc first\nb\na\n");
    assert_eq!(files_of(dir.path(), "HEAD~1")?, "", "kept, though emptied");
    Ok(())
}

#[test]
fn gives_the_steps_left_once_a_patch_conflicts() -> Result<()> {
    let (dir, repo, hashes) = four_commits()?;
    // `three`'s line, put into `one`, where `two`'s line isn't yet to place it after.
    let patch = patch_of(dir.path(), &hashes[1])?;
    let left = run_steps(
        &repo,
        &[
            PatchStep::Rebase {
                stop: RebaseStop {
                    base: None,
                    edit: edit_at(&hashes[3]),
                },
                keep_emptied: false,
            },
            PatchStep::Apply {
                patch: PatchText::Text(patch),
                reverse: false,
            },
            PatchStep::AmendHead,
            PatchStep::Continue,
        ],
    )?;
    assert_eq!(left, [PatchStep::AmendHead, PatchStep::Continue]);
    assert_eq!(repo.operation().current(), Some(Operation::Rebase));
    Ok(())
}

#[test]
fn aborts_the_rebase_a_failing_step_started() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    let error = run_steps(
        &repo,
        &[
            PatchStep::Rebase {
                stop: RebaseStop {
                    base: Some(hashes[3].clone()),
                    edit: edit_at(&hashes[2]),
                },
                keep_emptied: false,
            },
            PatchStep::Apply {
                patch: PatchText::Text("not a patch".into()),
                reverse: true,
            },
        ],
    );
    assert!(error.is_err());
    assert_eq!(repo.operation().current(), None);
    assert_eq!(subjects(dir.path())?, "d\nc\nb\na\n");
    Ok(())
}

fn stop_at(hash: &str) -> RebaseStop {
    RebaseStop {
        base: Some(format!("{hash}^")),
        edit: edit_at(hash),
    }
}

/// A repository on `main` whose commits each write all of `file`, so that they conflict when
/// one below them changes.
struct Rewritten {
    dir: tempfile::TempDir,
    repo: Repo,
}

impl Rewritten {
    fn new() -> Result<Self> {
        isolate();
        let dir = seed_repo("rebase:rewritten", |path| {
            git(path, &["init", "-q", "-b", "main"])?;
            std::fs::write(path.join("file"), "base")?;
            git(path, &["add", "file"])?;
            git(path, &["commit", "-q", "-m", "base"])?;
            Ok(())
        })?;
        let repo = open_repo(dir.path())?;
        Ok(Self { dir, repo })
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        git(self.dir.path(), args)
    }

    fn stage(&self, content: &str) -> Result<()> {
        std::fs::write(self.dir.path().join("file"), content)?;
        self.git(&["add", "file"])?;
        Ok(())
    }

    /// Commits `file` as `name`, giving the commit's hash.
    fn commit(&self, name: &str) -> Result<String> {
        self.stage(name)?;
        self.git(&["commit", "-q", "-m", name])?;
        self.repo.head_hash()
    }

    /// Merges `topic`, which conflicts, as `merge`.
    fn merge_topic(&self) -> Result<String> {
        self.git(&["checkout", "-q", "-b", "topic", "HEAD~1"])?;
        self.commit("topic")?;
        self.git(&["checkout", "-q", "main"])?;
        assert!(self.git(&["merge", "-q", "topic"]).is_err());
        self.commit("merge")
    }

    fn proceed(&self) -> Result<Ran> {
        let operation = self
            .repo
            .operation()
            .current()
            .context("nothing is under way")?;
        self.repo.operation().run_to_conflicts(
            self.repo
                .operation()
                .command(operation, OperationStep::Continue),
        )
    }

    fn resolve(&self, content: &str) -> Result<Ran> {
        self.stage(content)?;
        self.proceed()
    }

    fn reword(&self, stop: &RebaseStop, summary: &str, description: &str) -> Result<Ran> {
        self.repo
            .rebase()
            .reword(POORGIT.as_ref(), stop, summary, description)
    }

    fn amend(&self, hash: &str) -> Result<Ran> {
        let base = format!("{hash}^");
        self.repo
            .rebase()
            .amend_into(POORGIT.as_ref(), Some(&base), hash)
    }
}

#[test]
fn rewords_an_older_commit() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    rewritten.commit("newer")?;
    assert_eq!(
        rewritten.reword(&stop_at(&older), "reworded", "and why")?,
        Ran::Done
    );
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(
        rewritten.git(&["log", "--format=%s:%b"])?,
        "newer:\nreworded:and why\n\nbase:\n"
    );
    Ok(())
}

#[test]
fn rewords_a_commit_below_a_merge_that_conflicts_again() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    rewritten.merge_topic()?;
    rewritten.commit("newer")?;
    assert_eq!(
        rewritten.reword(&stop_at(&older), "reworded", "")?,
        Ran::Conflicts
    );
    assert_eq!(subjects(rewritten.dir.path())?, "reworded\nbase\n");
    let todos: Vec<(String, CommitStatus)> = rewritten
        .repo
        .rebase()
        .commits()?
        .into_iter()
        .map(|commit| (commit.subject, commit.status))
        .collect();
    assert_eq!(
        todos,
        [
            ("newer".into(), CommitStatus::Rebasing),
            ("merge".into(), CommitStatus::Conflicted),
        ]
    );
    assert_eq!(
        rewritten.resolve("merge")?,
        Ran::Done,
        "finishing the merge"
    );
    assert_eq!(
        rewritten.repo.operation().current(),
        Some(Operation::Rebase)
    );
    assert_eq!(rewritten.proceed()?, Ran::Done);
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(
        rewritten.git(&["log", "--first-parent", "--format=%s"])?,
        "newer\nmerge\nreworded\nbase\n"
    );
    Ok(())
}

#[test]
fn leaves_the_rebase_stopped_where_the_new_message_is_refused() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    rewritten.commit("newer")?;
    assert!(
        rewritten.reword(&stop_at(&older), "", "").is_err(),
        "an empty one"
    );
    assert_eq!(
        rewritten.repo.operation().current(),
        Some(Operation::Rebase)
    );
    assert_eq!(rewritten.repo.head_hash()?, older);
    Ok(())
}

#[test]
fn amends_staged_changes_into_an_older_commit() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    rewritten.git(&["commit", "-q", "--allow-empty", "-m", "newer"])?;
    rewritten.stage("amended")?;
    let file = rewritten.dir.path().join("file");
    std::fs::write(&file, "changed since")?;
    assert_eq!(rewritten.amend(&older)?, Ran::Done);
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(subjects(rewritten.dir.path())?, "newer\nolder\nbase\n");
    assert_eq!(rewritten.git(&["show", "HEAD~1:file"])?, "amended");
    assert_eq!(std::fs::read_to_string(file)?, "changed since");
    Ok(())
}

#[test]
fn finds_what_amending_an_older_commit_would_overwrite() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    let base = Some(hashes[3].as_str());
    git(dir.path(), &["rm", "-q", "--cached", "a"])?;
    let untracked = repo.losses().amending(base);
    assert!(untracked.is_err(), "{untracked:?}");
    std::fs::write(dir.path().join(".git/info/exclude"), "a\n")?;
    let ignored = DiscardLoss::Ignored(vec!["a".into()]);
    assert_eq!(repo.losses().amending(base)?, [ignored]);
    isolate();
    repo.rebase()
        .amend_into(POORGIT.as_ref(), base, &hashes[2])?;
    assert!(!dir.path().join("a").exists());
    Ok(())
}

#[test]
fn overwrites_nothing_by_dropping_all_that_changed_a_file() -> Result<()> {
    let (dir, repo, hashes) = independent_commits()?;
    git(dir.path(), &["rm", "-q", "--cached", "d"])?;
    git(dir.path(), &["commit", "-q", "-m", "untracked"])?;
    let untracked = repo.head_hash()?;
    let drop = |commits: &[&str]| {
        TodoEdit::Change(
            commits
                .iter()
                .map(|hash| TodoChange::new(*hash, TodoCommand::Drop))
                .collect(),
        )
    };
    let base = Some(hashes[1].as_str());
    let refused = repo.losses().rebasing(base, Some(&drop(&[&untracked])));
    assert!(refused.is_err(), "{refused:?}");
    let both = drop(&[&untracked, &hashes[0]]);
    assert_eq!(repo.losses().rebasing(base, Some(&both))?, []);
    run(repo.rebase().command(POORGIT.as_ref(), base, &both)?)?;
    assert_eq!(std::fs::read_to_string(dir.path().join("d"))?, "d\n");
    Ok(())
}

#[test]
fn amends_an_older_commit_through_conflicts() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    rewritten.commit("newer")?;
    rewritten.stage("amended")?;
    assert_eq!(rewritten.amend(&older)?, Ran::Conflicts, "melding it in");
    assert_eq!(rewritten.resolve("older amended")?, Ran::Conflicts, "newer");
    assert_eq!(rewritten.resolve("newer amended")?, Ran::Done);
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(subjects(rewritten.dir.path())?, "newer\nolder\nbase\n");
    assert_eq!(rewritten.git(&["show", "HEAD~1:file"])?, "older amended");
    assert_eq!(rewritten.git(&["show", "HEAD:file"])?, "newer amended");
    Ok(())
}

#[test]
fn starts_no_rebase_with_nothing_to_amend_a_commit_with() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    let newer = rewritten.commit("newer")?;
    assert!(rewritten.amend(&older).is_err());
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(rewritten.repo.head_hash()?, newer);
    Ok(())
}

#[test]
fn rewords_an_older_merge() -> Result<()> {
    let rewritten = Rewritten::new()?;
    rewritten.commit("older")?;
    let merge = rewritten.merge_topic()?;
    rewritten.commit("newer")?;
    let stop = RebaseStop {
        base: Some(merge),
        edit: TodoEdit::Break(Vec::new()),
    };
    assert_eq!(rewritten.reword(&stop, "reworded", "")?, Ran::Done);
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(
        rewritten.git(&["log", "--first-parent", "--format=%s"])?,
        "newer\nreworded\nolder\nbase\n"
    );
    assert_eq!(rewritten.git(&["show", "HEAD~1^2:file"])?, "topic");
    Ok(())
}

#[test]
fn rewords_an_older_merge_in_the_editor() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    let merge = rewritten.merge_topic()?;
    rewritten.commit("newer")?;
    let reword = TodoEdit::Change(vec![TodoChange::new(&merge, TodoCommand::Reword)]);
    let mut command =
        rewritten
            .repo
            .rebase()
            .in_editor_command(POORGIT.as_ref(), Some(&older), &reword)?;
    command
        .env
        .push(("GIT_EDITOR".to_owned(), "echo reworded >".to_owned()));
    run(command)?;
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(
        rewritten.git(&["log", "--first-parent", "--format=%s"])?,
        "newer\nreworded\nolder\nbase\n"
    );
    assert_eq!(rewritten.git(&["show", "HEAD~1^2:file"])?, "topic");
    Ok(())
}

#[test]
fn names_a_merge_aborted_in_a_rebase_until_it_is_made_again() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    rewritten.merge_topic()?;
    rewritten.commit("newer")?;
    assert_eq!(
        rewritten.reword(&stop_at(&older), "reworded", "")?,
        Ran::Conflicts
    );
    assert_eq!(rewritten.repo.rebase().aborted_merge()?, None, "not yet");
    rewritten.git(&["merge", "--abort"])?;
    assert_eq!(
        rewritten.repo.rebase().aborted_merge()?.as_deref(),
        Some("merge"),
        "as rebasing goes on without it"
    );
    assert!(rewritten.git(&["merge", "-q", "topic"]).is_err());
    rewritten.commit("merge")?;
    assert_eq!(
        rewritten.repo.rebase().aborted_merge()?,
        None,
        "made by hand"
    );
    Ok(())
}

#[test]
fn names_an_aborted_merge_that_has_no_commit_yet() -> Result<()> {
    for (todo, name) in [("merge topic", "topic"), ("merge topic # Join", "Join")] {
        let rewritten = Rewritten::new()?;
        let older = rewritten.commit("older")?;
        rewritten.git(&["checkout", "-q", "-b", "topic", "HEAD~1"])?;
        rewritten.commit("topic")?;
        rewritten.git(&["checkout", "-q", "main"])?;
        let edit = TodoEdit::Write(format!("pick {older}\n{todo}\n"));
        let base = format!("{older}^");
        let start = rewritten
            .repo
            .rebase()
            .command(POORGIT.as_ref(), Some(&base), &edit)?;
        assert_eq!(
            rewritten.repo.operation().run_to_conflicts(start)?,
            Ran::Conflicts
        );
        rewritten.git(&["merge", "--abort"])?;
        assert_eq!(
            rewritten.repo.rebase().aborted_merge()?.as_deref(),
            Some(name)
        );
    }
    Ok(())
}

/// As where the rebase ends while it is being read.
#[test]
fn names_no_aborted_merge_without_todos_to_read() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let todos = rewritten
        .dir
        .path()
        .join(".git/rebase-merge/git-rebase-todo");
    std::fs::create_dir_all(todos)?;
    assert_eq!(
        rewritten.repo.operation().current(),
        Some(Operation::Rebase)
    );
    assert_eq!(rewritten.repo.rebase().aborted_merge()?, None);
    Ok(())
}

/// git writes `SQUASH_MSG` for both.
#[test]
fn tells_a_squash_that_conflicts_in_a_rebase_from_a_squash_merge() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    let dropped = rewritten.commit("dropped")?;
    rewritten.git(&["branch", "topic"])?;
    let squashed = rewritten.commit("squashed")?;
    let edit = TodoEdit::Change(vec![
        TodoChange::new(&dropped, TodoCommand::Drop),
        TodoChange::new(&squashed, TodoCommand::Squash),
    ]);
    let base = format!("{older}^");
    let mut start = rewritten
        .repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&base), &edit)?;
    start.env.push(("GIT_EDITOR".to_owned(), "true".to_owned()));
    assert_eq!(
        rewritten.repo.operation().run_to_conflicts(start)?,
        Ran::Conflicts
    );
    assert_eq!(
        rewritten.repo.operation().current(),
        Some(Operation::Rebase)
    );
    rewritten.git(&["reset", "-q", "--hard"])?;
    rewritten.git(&["merge", "-q", "--squash", "topic"])?;
    assert_eq!(
        rewritten.repo.operation().current(),
        Some(Operation::SquashMerge)
    );
    Ok(())
}

#[test]
fn takes_a_patchs_steps_once_a_pick_that_couldnt_be_committed_can_be() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let dropped = rewritten.commit("dropped")?;
    rewritten.commit("conflicts")?;
    std::fs::write(rewritten.dir.path().join("other"), "other\n")?;
    rewritten.git(&["add", "other"])?;
    rewritten.git(&["commit", "-q", "-m", "refused"])?;
    let edit = TodoEdit::Change(vec![TodoChange::new(&dropped, TodoCommand::Drop)]);
    let base = format!("{dropped}^");
    let start = rewritten
        .repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&base), &edit)?;
    assert_eq!(
        rewritten.repo.operation().run_to_conflicts(start)?,
        Ran::Conflicts
    );
    rewritten.stage("conflicts")?;
    let hook = rewritten.dir.path().join(".git/hooks/prepare-commit-msg");
    std::fs::create_dir_all(rewritten.dir.path().join(".git/hooks"))?;
    write_executable(
        &hook,
        "#!/bin/sh\n[ \"$(git log -1 --format=%s)\" = base ]\n",
    )?;
    let mut steps = vec![PatchStep::Continue];
    let mut run = || {
        rewritten
            .repo
            .patches()
            .run_steps(|| Ok(POORGIT.as_ref()), &mut steps)
    };
    assert!(run().is_err());
    std::fs::remove_file(hook)?;
    assert_eq!(run()?, Ran::Done);
    assert_eq!(
        subjects(rewritten.dir.path())?,
        "refused\nconflicts\nbase\n"
    );
    Ok(())
}

#[test]
fn skips_commits_a_patchs_move_stops_at() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let dropped = rewritten.commit("dropped")?;
    rewritten.commit("skipped")?;
    rewritten.commit("newer")?;
    let edit = TodoEdit::Change(vec![TodoChange::new(&dropped, TodoCommand::Drop)]);
    let base = format!("{dropped}^");
    let start = rewritten
        .repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&base), &edit)?;
    assert_eq!(
        rewritten.repo.operation().run_to_conflicts(start)?,
        Ran::Conflicts
    );
    let commit = PatchStep::Commit {
        summary: "moved".into(),
        description: String::new(),
    };
    let left = run_steps(&rewritten.repo, &[PatchStep::Skip, commit.clone()])?;
    assert_eq!(left, [PatchStep::Continue, commit], "`newer` conflicts");
    rewritten.stage("newer")?;
    assert_eq!(run_steps(&rewritten.repo, &left[..1])?, []);
    assert_eq!(subjects(rewritten.dir.path())?, "newer\nbase\n");
    Ok(())
}

/// Moves a patch into `target`, which conflicts, once `resolve` has resolved it.
fn move_into_conflicting(resolve: impl Fn(&Rewritten) -> Result<()>) -> Result<Rewritten> {
    let rewritten = Rewritten::new()?;
    let dropped = rewritten.commit("dropped")?;
    let target = rewritten.commit("target")?;
    rewritten.git(&["commit", "-q", "--allow-empty", "-m", "newer"])?;
    let edit = TodoEdit::Change(vec![
        TodoChange::new(&dropped, TodoCommand::Edit),
        TodoChange::new(&target, TodoCommand::Edit),
    ]);
    let base = format!("{dropped}^");
    run(rewritten
        .repo
        .rebase()
        .command(POORGIT.as_ref(), Some(&base), &edit)?)?;
    rewritten.stage("amended")?;
    rewritten.git(&["commit", "-q", "--amend", "--no-edit"])?;
    let patch = "diff --git a/moved b/moved\nnew file mode 100644\n--- /dev/null\n\
                 +++ b/moved\n@@ -0,0 +1 @@\n+moved\n";
    let mut steps = vec![
        PatchStep::Continue,
        PatchStep::ChangeCommit {
            hash: target,
            onto: None,
        },
        PatchStep::Apply {
            patch: PatchText::Text(patch.into()),
            reverse: false,
        },
        PatchStep::AmendHead,
        PatchStep::Continue,
    ];
    let mut run = || {
        rewritten
            .repo
            .patches()
            .run_steps(|| Ok(POORGIT.as_ref()), &mut steps)
    };
    assert_eq!(run()?, Ran::Conflicts);
    assert!(run().is_err(), "its conflicts aren't resolved");
    resolve(&rewritten)?;
    assert_eq!(run()?, Ran::Done);
    assert_eq!(rewritten.repo.operation().current(), None);
    assert_eq!(
        subjects(rewritten.dir.path())?,
        "newer\ntarget\ndropped\nbase\n"
    );
    Ok(rewritten)
}

#[test]
fn moves_a_patch_into_a_commit_that_conflicts() -> Result<()> {
    let files = |rewritten: &Rewritten| files_of(rewritten.dir.path(), "HEAD~1");
    let resolved = move_into_conflicting(|rewritten| rewritten.stage("target"))?;
    assert_eq!(files(&resolved)?, "file\nmoved\n");
    let by_hand = move_into_conflicting(|rewritten| {
        rewritten.stage("target")?;
        rewritten.git(&["commit", "-q", "--no-edit"])?;
        Ok(())
    })?;
    assert_eq!(files(&by_hand)?, "file\nmoved\n");
    Ok(())
}

#[test]
fn moves_a_patch_into_a_commit_whose_conflicts_leave_nothing_of_it() -> Result<()> {
    let files = |rewritten: &Rewritten| files_of(rewritten.dir.path(), "HEAD~1");
    let emptied = move_into_conflicting(|rewritten| rewritten.stage("amended"))?;
    assert_eq!(files(&emptied)?, "moved\n");
    let reset = move_into_conflicting(|rewritten| {
        rewritten.git(&["reset", "-q", "--hard"])?;
        Ok(())
    })?;
    assert_eq!(files(&reset)?, "moved\n");
    Ok(())
}

#[test]
fn moves_a_patch_into_a_commit_left_empty_without_it() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let moved = rewritten.dir.path().join("moved");
    std::fs::write(&moved, "moved\n")?;
    rewritten.git(&["add", "moved"])?;
    rewritten.git(&["commit", "-q", "-m", "adds"])?;
    let adds = rewritten.repo.head_hash()?;
    rewritten.git(&["rm", "-q", "moved"])?;
    rewritten.git(&["commit", "-q", "-m", "removes"])?;
    let removes = rewritten.repo.head_hash()?;
    rewritten.commit("newer")?;
    let patch = patch_of(rewritten.dir.path(), &adds)?;
    let stop = RebaseStop {
        base: Some(format!("{adds}^")),
        edit: TodoEdit::Change(vec![
            TodoChange::new(&adds, TodoCommand::Edit),
            TodoChange::new(&removes, TodoCommand::Edit),
        ]),
    };
    let steps = PatchOp::MoveUp {
        stop,
        target: removes,
    }
    .steps(&adds, patch.clone(), patch);
    assert_eq!(run_steps(&rewritten.repo, &steps)?, []);
    assert_eq!(
        subjects(rewritten.dir.path())?,
        "newer\nremoves\nadds\nbase\n"
    );
    assert_eq!(files_of(rewritten.dir.path(), "HEAD~1")?, "moved\n");
    Ok(())
}

/// Discards the changes of commit `hash` to `paths`, the rebase stopping at it by `stop`, giving
/// the steps left.
fn discard_at(
    repo: &Repo,
    hash: &str,
    stop: &RebaseStop,
    paths: &[&str],
) -> Result<Vec<PatchStep>> {
    let paths: Vec<_> = paths.iter().map(|path| (*path).into()).collect();
    run_steps(repo, &PatchStep::discarding_files(hash, stop, &paths))
}

fn write(dir: &Path, files: &[(&str, &str)]) -> Result<()> {
    for (name, content) in files {
        std::fs::write(dir.join(name), content)?;
    }
    Ok(())
}

/// Commits everything as `name`, giving the commit's hash.
fn commit_all(dir: &Path, name: &str) -> Result<String> {
    git(dir, &["add", "."])?;
    git(dir, &["commit", "-q", "--allow-empty", "-m", name])?;
    open_repo(dir)?.head_hash()
}

/// A repository whose second commit, given, changes `[id]` and `i`, deletes `gone`, adds `new`,
/// makes `script` executable, replaces `link` by a link and renames `from` to `to`, and whose
/// third adds `later`.
fn changed_in_every_way() -> Result<(tempfile::TempDir, Repo, String)> {
    isolate();
    let dir = seed_repo("rebase:changed_in_every_way", |path| {
        git(path, &["init", "-q", "-b", "main"])?;
        let all = ["[id]", "i", "gone", "script", "link", "from"];
        write(path, &all.map(|name| (name, name)))?;
        commit_all(path, "base")?;
        write(
            path,
            &[("[id]", "changed"), ("i", "changed"), ("new", "new")],
        )?;
        for name in ["gone", "link"] {
            std::fs::remove_file(path.join(name))?;
        }
        std::fs::set_permissions(path.join("script"), std::fs::Permissions::from_mode(0o755))?;
        std::os::unix::fs::symlink("i", path.join("link"))?;
        git(path, &["mv", "from", "to"])?;
        commit_all(path, "changed")?;
        write(path, &[("later", "later")])?;
        commit_all(path, "later")?;
        Ok(())
    })?;
    let repo = open_repo(dir.path())?;
    let changed = repo
        .history()
        .commits(&repo.refs()?, 2, &[])?
        .into_iter()
        .nth(1)
        .context("missing changed commit")?
        .hash;
    Ok((dir, repo, changed))
}

#[test]
fn discards_a_commits_changes_to_files() -> Result<()> {
    let (dir, repo, changed) = changed_in_every_way()?;
    write(
        dir.path(),
        &[("later", "uncommitted"), ("untracked", "kept")],
    )?;
    let left = discard_at(
        &repo,
        &changed,
        &stop_at(&changed),
        &["[id]", "new", "gone"],
    )?;
    assert_eq!(left, []);
    assert_eq!(files_of(dir.path(), "HEAD~1")?, "i\nlink\nscript\nto\n");
    assert_eq!(
        git(dir.path(), &["status", "--porcelain"])?,
        " M later\n?? untracked\n"
    );

    let changed = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
    let rest = ["i", "link", "script", "to", "from"];
    discard_at(&repo, &changed, &stop_at(&changed), &rest)?;
    assert_eq!(files_of(dir.path(), "HEAD~1")?, "");
    assert_eq!(subjects(dir.path())?, "later\nchanged\nbase\n");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("later"))?,
        "uncommitted"
    );
    Ok(())
}

#[test]
fn discards_changes_of_the_first_commit_and_of_a_merge() -> Result<()> {
    let (dir, repo, _) = changed_in_every_way()?;
    let root = git(dir.path(), &["rev-parse", "HEAD~2"])?.trim().to_owned();
    let from_root = RebaseStop {
        base: None,
        edit: edit_at(&root),
    };
    let git = |args: &[&str]| git(dir.path(), args);
    git(&["reset", "-q", "--hard", &root])?;
    discard_at(&repo, &root, &from_root, &["i", "gone"])?;
    assert_eq!(files_of(dir.path(), "HEAD")?, "[id]\nfrom\nlink\nscript\n");

    git(&["switch", "-q", "-c", "topic"])?;
    write(dir.path(), &[("topic1", ""), ("topic2", "")])?;
    commit_all(dir.path(), "topic")?;
    git(&["switch", "-q", "main"])?;
    git(&["merge", "-q", "--no-ff", "-m", "merge", "topic"])?;
    let merge = repo.head_hash()?;
    write(dir.path(), &[("later", "")])?;
    commit_all(dir.path(), "later")?;
    let at_merge = RebaseStop {
        base: Some(merge.clone()),
        edit: TodoEdit::Break(Vec::new()),
    };
    discard_at(&repo, &merge, &at_merge, &["topic1"])?;
    assert_eq!(
        git(&["diff", "--name-only", "HEAD~1^1", "HEAD~1"])?,
        "topic2\n"
    );
    assert_eq!(git(&["log", "-1", "--format=%s", "HEAD~1^2"])?, "topic\n");
    Ok(())
}

#[test]
fn records_what_a_commit_became_by_discarding() -> Result<()> {
    let (_dir, repo, changed) = changed_in_every_way()?;
    let root = repo
        .history()
        .commits(&repo.refs()?, 9, &[])?
        .last()
        .context("no root")?
        .hash
        .clone();
    let from_root = RebaseStop {
        base: None,
        edit: stop_at(&root).edit,
    };
    for (hash, stop, position) in [(&changed, stop_at(&changed), 1), (&root, from_root, 2)] {
        discard_at(&repo, hash, &stop, &["i"])?;
        let commits = repo.history().commits(&repo.refs()?, 9, &[])?;
        let became = &commits.get(position).context("gone")?.hash;
        assert_ne!(became, hash);
        let reflog = repo.history().reflog("HEAD")?;
        assert_eq!(amended_versions(&reflog, hash), [hash, became]);
    }
    Ok(())
}

#[test]
fn stops_where_a_later_commit_needs_what_is_discarded() -> Result<()> {
    let rewritten = Rewritten::new()?;
    let older = rewritten.commit("older")?;
    let newer = rewritten.commit("newer")?;
    let left = discard_at(&rewritten.repo, &older, &stop_at(&older), &["file"])?;
    assert_eq!(left, [PatchStep::Continue]);
    assert_eq!(
        rewritten.repo.operation().current(),
        Some(Operation::Rebase)
    );
    run(rewritten
        .repo
        .operation()
        .command(Operation::Rebase, OperationStep::Abort))?;
    assert_eq!(rewritten.repo.head_hash()?, newer);
    Ok(())
}

#[test]
fn discards_no_changes_but_those_chosen() -> Result<()> {
    let (dir, repo, _) = changed_in_every_way()?;
    std::fs::remove_file(dir.path().join("i"))?;
    std::fs::create_dir(dir.path().join("i"))?;
    write(dir.path(), &[("i/inside", "new")])?;
    let replaced = commit_all(dir.path(), "a directory")?;
    let refused = discard_at(&repo, &replaced, &stop_at(&replaced), &["i"]);
    assert!(
        refused.is_err_and(|error| error.to_string().contains("i/inside")),
        "it can't be there beside the file"
    );
    assert_eq!(repo.operation().current(), None);
    assert_eq!(repo.head_hash()?, replaced);
    discard_at(&repo, &replaced, &stop_at(&replaced), &["i", "i/inside"])?;
    assert_eq!(std::fs::read_to_string(dir.path().join("i"))?, "changed");
    Ok(())
}

/// What discarding from `HEAD~1` would lose, in a repository whose commits since `base` deleted
/// `gone`, `dir/file`, `caf\u{e9}` and the submodule `lib`, once `script` has run.
fn losses_after(script: &str) -> Result<Vec<DiscardLoss>> {
    let (dir, repo, _) = changed_in_every_way()?;
    let git = |args: &[&str]| git(dir.path(), args);
    write(dir.path(), &[("kept", "")])?;
    commit_all(dir.path(), "older")?;
    git(&["rm", "-q", "kept"])?;
    git(&["commit", "-q", "-m", "older deletion"])?;
    std::fs::create_dir(dir.path().join("dir"))?;
    write(
        dir.path(),
        &[
            ("gone", ""),
            ("dir/file", ""),
            ("caf\u{e9}", ""),
            ("kept", ""),
        ],
    )?;
    git(&["add", "."])?;
    let library = format!("160000,{},lib", repo.head_hash()?);
    git(&["update-index", "--add", "--cacheinfo", &library])?;
    git(&["commit", "-q", "-m", "added"])?;
    git(&["rm", "-q", "-r", "gone", "dir", "caf\u{e9}"])?;
    git(&["rm", "-q", "--cached", "lib"])?;
    git(&["commit", "-q", "-m", "deleted"])?;
    git(&["commit", "-q", "--allow-empty", "-m", "later"])?;
    let changed = git(&["rev-parse", "HEAD~1"])?.trim().to_owned();
    let output = std::process::Command::new("sh")
        .args(["-ec", script])
        .current_dir(dir.path())
        .output()?;
    assert!(output.status.success(), "{output:?}");
    repo.losses().taking_back(
        &changed,
        Some(&format!("{changed}^")),
        &["i".into(), "kept".into()],
    )
}

/// Writes `content` and its own path to each of `files`, all in one directory, which it makes.
fn write_many(dir: &Path, files: &[String], content: &str) -> Result<()> {
    let first = dir.join(files.first().context("no files")?);
    std::fs::create_dir_all(first.parent().context("no directory")?)?;
    for file in files {
        std::fs::write(dir.join(file), format!("{content} {file}"))?;
    }
    Ok(())
}

#[test]
fn discards_more_files_than_one_command_takes() -> Result<()> {
    let (dir, repo, _) = changed_in_every_way()?;
    let files = more_paths_than_one_command_takes();
    write_many(dir.path(), &files, "added")?;
    let added = commit_all(dir.path(), "many")?;
    write_many(dir.path(), &files, "changed")?;
    let changed = commit_all(dir.path(), "changed")?;
    let paths: Vec<&str> = files.iter().map(String::as_str).collect();
    assert_eq!(discard_at(&repo, &changed, &stop_at(&changed), &paths)?, []);
    let emptied = git(dir.path(), &["diff", "--name-only", &added, "HEAD"])?;
    assert_eq!(emptied, "", "each as it was");
    Ok(())
}

#[test]
fn finds_more_ignored_files_than_one_command_takes() -> Result<()> {
    let (dir, repo, _) = changed_in_every_way()?;
    let files = more_paths_than_one_command_takes();
    write_many(dir.path(), &files, "added")?;
    commit_all(dir.path(), "many")?;
    git(dir.path(), &["rm", "-r", "-q", "many"])?;
    let deleted = commit_all(dir.path(), "deleted")?;
    write_many(dir.path(), &files, "ignored")?;
    write(dir.path(), &[(".git/info/exclude", "many")])?;
    let losses =
        repo.losses()
            .taking_back(&deleted, Some(&format!("{deleted}^")), &["i".into()])?;
    assert_eq!(losses, [DiscardLoss::Ignored(files)]);
    Ok(())
}

#[test]
fn finds_all_that_a_rebase_would_overwrite() -> Result<()> {
    let ignored =
        |paths: &[&str]| DiscardLoss::Ignored(paths.iter().map(ToString::to_string).collect());
    let history = |path: &str| DiscardLoss::History(path.to_owned());
    let ignore_all = "echo '*' > .git/info/exclude;";
    let cases: &[(&str, &[DiscardLoss])] = &[
        ("", &[]),
        ("echo > gone", &[ignored(&["gone"])]),
        (
            "mkdir -p gone/sub; echo > gone/secret1; echo > gone/secret2; echo > gone/sub/secret3",
            &[ignored(&[
                "gone/secret1",
                "gone/secret2",
                "gone/sub/secret3",
            ])],
        ),
        (
            "mkdir dir; echo > dir/file; echo > dir/stays",
            &[ignored(&["dir/file"])],
        ),
        ("echo > dir", &[ignored(&["dir"])]),
        ("ln -s kept dir", &[ignored(&["dir"])]),
        ("git init -q gone", &[history("gone")]),
        (
            "git init -q gone/nested; echo > gone/a",
            &[history("gone/nested"), ignored(&["gone/a"])],
        ),
        ("mkdir -p lib; echo > lib/left", &[]),
        ("rm -rf lib; echo > lib", &[ignored(&["lib"])]),
        (
            "rm kept; mkdir kept; echo > kept/a",
            &[ignored(&["kept/a"])],
        ),
        (
            "git rm -q --cached kept; echo edited > kept",
            &[DiscardLoss::Staged(vec!["kept".into()])],
        ),
    ];
    check_each(cases, |(script, losses)| {
        assert_eq!(
            losses_after(&format!("{ignore_all} {script}"))?,
            *losses,
            "{script}"
        );
        Ok(())
    })?;
    if poorgit_platform::git::CAN_COMPOSE_ACCENTS {
        let decomposed =
            format!("{ignore_all} git config core.precomposeUnicode true; echo > cafe\u{301}");
        assert_eq!(losses_after(&decomposed)?, [ignored(&["caf\u{e9}"])]);
        let tracked = "git config core.precomposeUnicode true; echo > cafe\u{301}; git add .; git commit -qm again";
        assert_eq!(losses_after(tracked)?, []);
    }
    let submodule = |path: &str| {
        format!(
            "git -c protocol.file.allow=always submodule --quiet add \"$PWD\" {path};
            git commit -qm submodule; echo edited > {path}/file"
        )
    };
    for path in ["gone", "dir", "gone/lib"] {
        assert_eq!(
            losses_after(&submodule(path))?,
            [DiscardLoss::Changes(path.into())]
        );
    }
    // git refuses to overwrite these only where no `.gitignore` it goes through ignores them.
    for untracked in [
        "echo > gone",
        "mkdir gone; echo > gone/a",
        "rm kept; mkdir kept; echo > kept/a",
    ] {
        let refused = losses_after(untracked);
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.to_string().contains("untracked")),
            "{untracked}: {refused:?}"
        );
    }
    Ok(())
}

#[test]
fn discards_a_submodules_change_leaving_it_as_it_is() -> Result<()> {
    let (dir, repo, _) = changed_in_every_way()?;
    let (library, _, _) = changed_in_every_way()?;
    let source = library.path().display().to_string();
    git(dir.path(), &["submodule", "--quiet", "add", &source, "lib"])?;
    commit_all(dir.path(), "submodule")?;
    git(&dir.path().join("lib"), &["checkout", "-q", "HEAD~1"])?;
    let updated = commit_all(dir.path(), "update submodule")?;
    git(dir.path(), &["config", "submodule.recurse", "true"])?;
    write(dir.path(), &[("lib/i", "uncommitted")])?;
    discard_at(&repo, &updated, &stop_at(&updated), &["lib"])?;
    assert_eq!(files_of(dir.path(), "HEAD")?, "");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("lib/i"))?,
        "uncommitted"
    );
    Ok(())
}

/// A repository on `topic`, whose commits `one`, `two` and `three` each add a file of that name,
/// beside a commit `new` on `main`, then changed by `script`, a shell script.
fn beside_main(script: &str) -> Result<(tempfile::TempDir, Repo)> {
    isolate();
    let dir = tempfile::tempdir()?;
    let script = format!(
        "add() {{ echo $1 > $1; git add $1; git commit -qm $1; }}
        git init -q -b main; add base
        git checkout -qb topic; add one; add two; add three
        git checkout -q main; add new; git checkout -q topic
        {script}"
    );
    let output = std::process::Command::new("sh")
        .args(["-ec", &script])
        .current_dir(dir.path())
        .output()?;
    assert!(output.status.success(), "{script}: {output:?}");
    let repo = open_repo(dir.path())?;
    Ok((dir, repo))
}

fn onto_main() -> RebaseOnto {
    RebaseOnto {
        branch: "refs/heads/main".into(),
        marked_base: None,
        interactive: false,
    }
}

/// Rebases as the app does, unless that would lose something.
fn rebase_onto(repo: &Repo, rebase: &RebaseOnto) -> Result<Ran> {
    let losses = repo.rebase().onto_losses(rebase)?;
    anyhow::ensure!(losses.is_empty(), "{losses:?}");
    repo.operation()
        .run_to_conflicts(repo.rebase().onto_command(POORGIT.as_ref(), rebase)?)
}

#[test]
fn rebases_the_checked_out_branch_onto_another() -> Result<()> {
    let rebased = "three\ntwo\none\nnew\nbase\n";
    let cases = [
        ("", rebased),
        ("git tag main topic~1", rebased),
        ("git checkout -q --detach", rebased),
        ("echo dirty > base; echo untracked > untracked", rebased),
        (
            "git commit -qm empty --allow-empty",
            "empty\nthree\ntwo\none\nnew\nbase\n",
        ),
        ("git checkout -qB topic main~1", "new\nbase\n"),
        (
            "git merge -q --ff-only topic; git checkout -qB topic main; add four",
            "four\nnew\nbase\n",
        ),
        // Dropped once they change nothing.
        (
            "git checkout -q main; add one; echo 1 >> one; git commit -qam 1; git checkout -q topic
            git reset -q --hard main~2; (echo one; echo 1) > one; git add .; git commit -qm both",
            "1\none\nnew\nbase\n",
        ),
        (
            "git config rebase.autosquash true; git commit -qm 'fixup! one' --allow-empty",
            "fixup! one\nthree\ntwo\none\nnew\nbase\n",
        ),
    ];
    check_each(cases, |(script, expected)| {
        let (dir, repo) = beside_main(script)?;
        let before = git(dir.path(), &["status", "--porcelain"])?;
        assert_eq!(rebase_onto(&repo, &onto_main())?, Ran::Done, "{script}");
        assert_eq!(subjects(dir.path())?, expected, "{script}");
        assert_eq!(
            git(dir.path(), &["status", "--porcelain"])?,
            before,
            "{script}"
        );
        assert_eq!(repo.operation().current(), None, "{script}");
        Ok(())
    })
}

#[test]
fn rebases_merges_and_the_branches_of_the_stack_but_no_copy() -> Result<()> {
    let (dir, repo) = beside_main(
        "git config rebase.updateRefs true; git branch below topic~1
        git checkout -qb side topic~1; add side; git checkout -q topic
        git merge -q --no-edit side; git branch -D side -q; git branch copy",
    )?;
    let copied = git(dir.path(), &["rev-parse", "copy"])?;
    assert_eq!(rebase_onto(&repo, &onto_main())?, Ran::Done);
    let first_parents = ["log", "--first-parent", "--format=%s"];
    assert_eq!(
        git(dir.path(), &first_parents)?,
        "Merge branch 'side' into topic\nthree\ntwo\none\nnew\nbase\n"
    );
    assert_eq!(
        git(dir.path(), &["log", "--format=%s", "below"])?,
        "two\none\nnew\nbase\n"
    );
    assert_eq!(git(dir.path(), &["rev-parse", "copy"])?, copied);
    Ok(())
}

#[test]
fn rebases_only_the_commits_above_a_marked_base() -> Result<()> {
    let (dir, repo) = beside_main("")?;
    let marked = |revision| -> Result<RebaseOnto> {
        Ok(RebaseOnto {
            marked_base: Some(git(dir.path(), &["rev-parse", revision])?.trim().into()),
            ..onto_main()
        })
    };
    for (revision, why) in [
        ("HEAD", "no commits above"),
        ("main", "isn't in the checked-out branch"),
    ] {
        let refused = rebase_onto(&repo, &marked(revision)?);
        let error = refused.err().context("it was rebased")?.to_string();
        assert!(error.contains(why), "{error}");
    }
    assert_eq!(rebase_onto(&repo, &marked("HEAD~2")?)?, Ran::Done);
    assert_eq!(subjects(dir.path())?, "three\ntwo\nnew\nbase\n");
    Ok(())
}

#[test]
fn stops_an_interactive_rebase_onto_a_branch_before_its_first_todo() -> Result<()> {
    let (dir, repo) = beside_main("")?;
    let rebase = RebaseOnto {
        interactive: true,
        ..onto_main()
    };
    assert_eq!(rebase_onto(&repo, &rebase)?, Ran::Done);
    assert_eq!(subjects(dir.path())?, "new\nbase\n");
    let todos = repo.rebase().commits()?;
    let subjects_of = |commits: &[poorgit_git::Commit]| -> Vec<String> {
        commits
            .iter()
            .map(|commit| commit.subject.clone())
            .collect()
    };
    assert_eq!(subjects_of(&todos), ["three", "two", "one"]);
    repo.rebase()
        .change_todos(&[TodoChange::new(&todos[1].hash, TodoCommand::Drop)])?;
    assert_eq!(repo.rebase().go_on()?, Ran::Done);
    assert_eq!(subjects(dir.path())?, "three\none\nnew\nbase\n");
    Ok(())
}

#[test]
fn finds_what_a_rebase_onto_a_branch_would_lose() -> Result<()> {
    let ignored = |path: &str| vec![DiscardLoss::Ignored(vec![path.into()])];
    let staged = |path: &str| vec![DiscardLoss::Staged(vec![path.into()])];
    let cases = [
        (
            "echo mine > new; echo new > .git/info/exclude",
            ignored("new"),
        ),
        (
            "git rm -q two; git commit -qm gone; echo mine > two; echo two > .git/info/exclude",
            ignored("two"),
        ),
        ("echo staged > one; git add one; rm one", staged("one")),
        (
            "echo staged > one; git add one; echo one > one",
            staged("one"),
        ),
        (
            "echo staged > new2; git add new2; echo more > new2",
            staged("new2"),
        ),
        (
            "printf 'a\\0' > one; git add one; printf 'b\\0' > one",
            staged("one"),
        ),
        ("git add --chmod=+x one", staged("one")),
        (
            "git init -q lib; lib() { git -C lib commit -q --allow-empty -m $1; }
            lib 1; git add lib; git commit -qm lib; lib 2; git add lib; lib 3",
            staged("lib"),
        ),
        (
            "echo one > .git/info/exclude; git rm -q --cached one",
            staged("one"),
        ),
        // What is staged is still there on disk, beside what isn't.
        (
            "seq 20 > lines; git add .; git commit -qm lines; (echo a; seq 2 20) > lines; git add .
            (echo a; seq 2 19; echo b) > lines",
            vec![],
        ),
        (
            "seq 9 > lines; git add .; git commit -qm lines; (seq 4; echo a; seq 6 9) > lines
            git add .; (seq 3; echo b; echo a; echo c; seq 7 9) > lines",
            vec![],
        ),
        ("echo staged > one; git add one; echo more >> one", vec![]),
        (
            "echo staged > new2; git add new2; echo more >> new2; chmod +x new2",
            vec![],
        ),
        (
            "seq 20 > lines; git add .; git commit -qm lines; (echo a; seq 2 20) > lines; git add .
            (seq 19; echo b) > lines",
            staged("lines"),
        ),
        (
            "seq 20 > lines; git add .; git commit -qm lines; seq 2 20 > lines; git add .
            (seq 19; echo b) > lines",
            staged("lines"),
        ),
        // Text, though its attributes have git show no diff of it.
        (
            "echo 'one -diff' > .git/info/attributes; echo staged > one; git add one
            echo more >> one",
            vec![],
        ),
        (
            "echo 'new2 binary' > .git/info/attributes; echo staged > new2; git add new2
            echo other > new2",
            staged("new2"),
        ),
        (
            "echo 'one binary' > .git/info/attributes; printf 'a\\0\\n' > one; git add one
            echo more >> one",
            staged("one"),
        ),
        // Put back as it was staged.
        ("echo staged > new2; git add new2; rm new2", vec![]),
        ("echo staged > one; git add one; echo other > two", vec![]),
        ("git rm -q --cached one", vec![]),
    ];
    check_each(cases, |(script, losses)| {
        let (_dir, repo) = beside_main(script)?;
        assert_eq!(repo.rebase().onto_losses(&onto_main())?, losses, "{script}");
        Ok(())
    })?;
    let (_dir, repo) = beside_main("echo mine > new")?;
    assert!(
        repo.rebase().onto_losses(&onto_main()).is_err(),
        "untracked"
    );
    Ok(())
}

#[test]
fn starts_no_rebase_that_would_forget_what_is_under_way() -> Result<()> {
    let beside = "git checkout -q main; echo > one; git add one; git commit -qm other
        git checkout -q topic";
    for (script, operation) in [
        (
            "git merge -q --no-commit --no-ff main".to_owned(),
            "a merge",
        ),
        ("git merge -q --squash main".to_owned(), "a merge"),
        (
            format!("{beside}; git cherry-pick main || true"),
            "a cherry-pick",
        ),
        (
            format!("{beside}; git format-patch -q -1 main; git am *.patch || true"),
            "a patch series",
        ),
        (
            "git rebase -q --exec false main || true".to_owned(),
            "a rebase",
        ),
    ] {
        let script = &script;
        let (dir, repo) = beside_main(script)?;
        let before = git(dir.path(), &["status"])?;
        let refused = rebase_onto(&repo, &onto_main());
        let error = refused.err().context("it was rebased")?.to_string();
        assert!(
            error.starts_with(&format!("{operation} is under way")),
            "{error}"
        );
        assert_eq!(git(dir.path(), &["status"])?, before, "{script}");
    }
    Ok(())
}

#[test]
fn undoes_and_redoes_a_rebase_onto_a_branch() -> Result<()> {
    for script in [
        "",
        "git checkout -q --detach",
        "git checkout -q --detach main~1",
    ] {
        let (dir, repo) = beside_main(script)?;
        let before = repo.head_hash()?;
        assert_eq!(rebase_onto(&repo, &onto_main())?, Ran::Done);
        let after = repo.head_hash()?;
        let step = undo::undo(&repo.history().reflog("HEAD")?).context("nothing to undo")?;
        repo.undo().take_step(&step, false)?;
        assert_eq!(repo.head_hash()?, before, "{script}");
        let step = undo::redo(&repo.history().reflog("HEAD")?).context("nothing to redo")?;
        repo.undo().take_step(&step, true)?;
        assert_eq!(repo.head_hash()?, after, "{script}");
        assert_eq!(git(dir.path(), &["status", "--porcelain"])?, "");
    }
    Ok(())
}
