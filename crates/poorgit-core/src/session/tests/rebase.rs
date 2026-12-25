use pretty_assertions::assert_eq;

use super::*;

#[tokio::test]
async fn changes_nothing_planned_on_a_head_that_moved() -> Result<()> {
    let dir = repo_with_commits(3)?;
    let rev = |name: &str| git(dir.path(), &["rev-parse", name]);
    let planned_on = rev("HEAD")?.trim().to_owned();
    let parent = rev("HEAD~1")?.trim().to_owned();
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "since"],
    )?;
    let moved_to = rev("HEAD")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let changes = |head: &str| {
        let head = Some(head.to_owned());
        [
            Change::Rebase {
                op: RebaseOp::Reword {
                    hash: moved_to.trim().to_owned(),
                    summary: "reworded".into(),
                    description: String::new(),
                },
                accepted: Vec::new(),
                head: head.clone(),
            },
            Change::Undo {
                step: undo::Step::SoftReset(parent.clone()),
                direction: UndoDirection::Undo,
                head: head.clone(),
            },
            Change::Discard {
                op: DiscardOp::Reset(Reset::To {
                    to: parent.clone(),
                    mode: ResetMode::Hard,
                    head,
                }),
                accepted: Vec::new(),
            },
        ]
    };
    for change in changes(&planned_on) {
        let action = change.action();
        session.send(Command::Change(change));
        let error = match done(&mut events).await? {
            Event::Rebased {
                result: Err(RebaseFailure::Failed(error)),
                ..
            }
            | Event::Undone {
                result: Err(error), ..
            }
            | Event::Discarded {
                result: Err(LossFailure::Failed(error)),
                ..
            } => error,
            event => anyhow::bail!("{event:?} rather than a failure to {action}"),
        };
        assert!(error.starts_with("HEAD has moved"), "{action}: {error}");
        assert_eq!(rev("HEAD")?, moved_to, "{action}");
        // Which may hold the index's lock.
        refreshed(&mut events).await?;
    }

    for change in changes(moved_to.trim()) {
        let action = change.action();
        git(dir.path(), &["reset", "-q", "--hard", moved_to.trim()])?;
        session.send(Command::Change(change));
        let event = done(&mut events).await?;
        assert!(!event.is_failure(), "{action}: {event:?}");
        assert_ne!(rev("HEAD")?, moved_to, "{action}");
        refreshed(&mut events).await?;
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn amends_the_head_it_was_chosen_for_and_no_other() -> Result<()> {
    let dir = repo_with_commits(2)?;
    let path = dir.path();
    git(path, &["config", "commit.gpgSign", "false"])?;
    let hook = path.join(".git/hooks/pre-commit");
    poorgit_git::test_support::write_executable(&hook, "#!/bin/sh\nexit 0\n")?;
    let rev = |name: &str| git(path, &["rev-parse", name]);
    let head = rev("HEAD")?.trim().to_owned();
    let parent = rev("HEAD~1")?;
    let (session, mut events) = open(path, quiet(), FetchTimes::default())?;
    let amend = |hash: &str| {
        Command::Change(Change::Rebase {
            op: RebaseOp::AmendTo(hash.to_owned()),
            accepted: Vec::new(),
            head: Some(hash.to_owned()),
        })
    };
    std::fs::write(path.join("amended"), "")?;
    git(path, &["add", "amended"])?;
    session.send(amend(&head));
    assert!(matches!(
        next(&mut events).await?,
        Event::Started("Amend commit")
    ));
    assert!(matches!(next(&mut events).await?, Event::HookStarted));
    assert!(matches!(
        next(&mut events).await?,
        Event::HookFinished { failed: false }
    ));
    assert!(matches!(
        next(&mut events).await?,
        Event::Rebased { result: Ok(()), .. }
    ));
    refreshed(&mut events).await?;
    assert_eq!(rev("HEAD~1")?, parent, "without a commit of its own");
    assert!(git(path, &["show", "--name-only", "HEAD"])?.contains("amended"));

    let head = rev("HEAD")?.trim().to_owned();
    std::fs::write(path.join("committed"), "")?;
    git(path, &["add", "committed"])?;
    session.send(Command::Change(Change::Commit(CommitOp::Commit {
        summary: "newer".into(),
        description: String::new(),
        skip_hooks: true,
    })));
    session.send(amend(&head));
    let answers = answers(&mut events, 2).await?;
    assert!(
        matches!(
            &answers[..],
            [
                Event::Committed { result: Ok(()), .. },
                Event::Rebased { result: Err(RebaseFailure::Failed(error)), .. }
            ] if error.starts_with("HEAD has moved")
        ),
        "{answers:?}"
    );
    assert_eq!(rev("HEAD~1")?.trim(), head);
    Ok(())
}

#[tokio::test]
async fn rewords_head_in_the_editor_without_a_rebase() -> Result<()> {
    let dir = repo_with_commits(2)?;
    let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    session.send(Command::Change(Change::Rebase {
        op: RebaseOp::RewordInEditor {
            hash: head.clone(),
            message: None,
        },
        accepted: Vec::new(),
        head: Some(head),
    }));
    let Event::TerminalRequested(command) = made(&mut events).await? else {
        anyhow::bail!("the editor needs the terminal");
    };
    assert!(
        command.args.iter().any(|arg| arg == "--amend"),
        "{command:?}"
    );
    session.send(Command::TerminalFinished(Ok(())));
    assert!(matches!(
        next(&mut events).await?,
        Event::Rebased { result: Ok(()), .. }
    ));
    Ok(())
}

#[tokio::test]
async fn steps_through_what_is_under_way_wherever_head_is() -> Result<()> {
    let dir = repo_with_commits(2)?;
    let before = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    // Stops at the last commit, for one to be made on top.
    git(
        dir.path(),
        &["rebase", "-q", "--no-ff", "--exec", "false", "HEAD~1"],
    )
    .expect_err("stops where the command fails");
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "since"],
    )?;
    session.send(Command::Change(Change::Rebase {
        op: RebaseOp::Step(Operation::Rebase, OperationStep::Abort),
        accepted: Vec::new(),
        head: Some("0".repeat(40)),
    }));
    let event = made(&mut events).await?;
    assert!(!event.is_failure(), "{event:?}");
    assert_eq!(git(dir.path(), &["rev-parse", "HEAD"])?.trim(), before);
    Ok(())
}

#[tokio::test]
async fn plans_a_merge_and_merges_once_what_it_loses_is_accepted() -> Result<()> {
    let dir = repo_with_commits(1)?;
    git(dir.path(), &["switch", "-q", "-c", "topic"])?;
    std::fs::write(dir.path().join("ignored"), "theirs\n")?;
    git(dir.path(), &["add", "ignored"])?;
    git(dir.path(), &["commit", "-q", "-m", "topic"])?;
    git(dir.path(), &["switch", "-q", "main"])?;
    std::fs::write(dir.path().join(".git/info/exclude"), "ignored\n")?;
    std::fs::write(dir.path().join("ignored"), "mine\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::PlanMerge("topic".into()));
    match next(&mut events).await? {
        Event::MergePlanned { branch, plan } => {
            assert_eq!(branch, "topic");
            let plan = plan.map_err(anyhow::Error::msg)?;
            assert!(plan.can_fast_forward);
        }
        event => anyhow::bail!("{event:?} rather than a merge plan"),
    }

    let op = RebaseOp::Merge {
        branch: "topic".into(),
        variant: poorgit_git::MergeVariant::FastForward,
    };
    session.send(Command::Change(Change::Rebase {
        op: op.clone(),
        accepted: Vec::new(),
        head: None,
    }));
    let losses = match next(&mut events).await? {
        Event::Rebased {
            op: done,
            result: Err(RebaseFailure::WouldLose(losses)),
        } => {
            assert_eq!(done, op);
            losses
        }
        event => anyhow::bail!("{event:?} rather than what it would lose"),
    };
    assert_eq!(losses, [DiscardLoss::Ignored(vec!["ignored".into()])]);

    session.send(Command::Change(Change::Rebase {
        op: op.clone(),
        accepted: losses,
        head: None,
    }));
    assert!(matches!(next(&mut events).await?, Event::Started("Merge")));
    assert!(matches!(
        next(&mut events).await?,
        Event::Rebased {
            op: done,
            result: Ok(()),
        } if done == op
    ));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ignored"))?,
        "theirs\n"
    );
    Ok(())
}

#[tokio::test]
async fn plans_a_rebase_and_checks_a_marked_base() -> Result<()> {
    let dir = repo_with_commits(2)?;
    let on_main = git(dir.path(), &["rev-parse", "main~1"])?.trim().to_owned();
    git(dir.path(), &["switch", "-q", "-c", "topic"])?;
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "topic"],
    )?;
    let on_topic = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::PlanRebase {
        branch: "refs/heads/main".into(),
        name: "main".into(),
    });
    match next(&mut events).await? {
        Event::RebasePlanned {
            branch,
            name,
            base_branch,
        } => {
            assert_eq!(branch, "refs/heads/main");
            assert_eq!(name, "main");
            assert_eq!(base_branch, Ok(Some("refs/heads/main".into())));
        }
        event => anyhow::bail!("{event:?} rather than a rebase plan"),
    }

    session.send(Command::CheckMarkedBase(on_main.clone()));
    assert!(matches!(
        next(&mut events).await?,
        Event::MarkedBaseChecked { hash, in_branch: Ok(true) } if hash == on_main
    ));

    git(dir.path(), &["switch", "-q", "main"])?;
    session.send(Command::CheckMarkedBase(on_topic.clone()));
    assert!(matches!(
        next(&mut events).await?,
        Event::MarkedBaseChecked { hash, in_branch: Ok(false) } if hash == on_topic
    ));
    Ok(())
}

#[tokio::test]
async fn reads_writes_and_resolves_a_conflicted_file() -> Result<()> {
    let dir = repo_with_file("base\n", "base\n")?;
    git(dir.path(), &["switch", "-q", "-c", "topic"])?;
    std::fs::write(dir.path().join("file1"), "theirs\n")?;
    git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
    git(dir.path(), &["switch", "-q", "main"])?;
    std::fs::write(dir.path().join("file1"), "ours\n")?;
    git(dir.path(), &["commit", "-q", "-am", "ours"])?;
    assert!(git(dir.path(), &["merge", "topic"]).is_err());
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::LoadConflicts("file1".into()));
    let text = match next(&mut events).await? {
        Event::ConflictsLoaded { path, result } => {
            assert_eq!(path, "file1");
            result.map_err(anyhow::Error::msg)?
        }
        event => anyhow::bail!("{event:?} rather than conflicts"),
    };
    assert!(text.contains("<<<<<<<"), "{text}");

    // Still conflicted, as the refresh after it would stage a file with no markers left.
    let content = format!("edited\n{text}");
    session.send(Command::Change(Change::WriteFile {
        path: "file1".into(),
        content: content.clone(),
    }));
    assert!(matches!(
        made(&mut events).await?,
        Event::FileWritten(Ok(()))
    ));
    refreshed(&mut events).await?;
    assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, content);

    session.send(Command::Change(Change::MergeFile {
        path: "file1".into(),
        strategy: MergeStrategy::Ours,
    }));
    assert!(matches!(
        made(&mut events).await?,
        Event::ConflictResolved(Ok(()))
    ));
    assert_eq!(index(&dir)?, "ours\n");
    refreshed(&mut events).await?;

    std::fs::write(dir.path().join("file1"), "edited\n")?;
    let stop = Repo::open(dir.path())?
        .stop()
        .context("nothing is under way")?;
    session.send(Command::FindUnstaged(stop.clone()));
    match next(&mut events).await? {
        Event::UnstagedFound {
            stop: found,
            result,
        } => {
            assert_eq!(found, stop);
            assert_eq!(result, Ok(vec!["file1".into()]));
        }
        event => anyhow::bail!("{event:?} rather than unstaged files"),
    }
    Ok(())
}

#[tokio::test]
async fn says_when_the_conflicts_it_stopped_for_are_resolved() -> Result<()> {
    let dir = repo_with_file("base\n", "base\n")?;
    git(dir.path(), &["switch", "-q", "-c", "topic"])?;
    std::fs::write(dir.path().join("file1"), "theirs\n")?;
    git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
    git(dir.path(), &["switch", "-q", "main"])?;
    std::fs::write(dir.path().join("file1"), "ours\n")?;
    git(dir.path(), &["commit", "-q", "-am", "ours"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    session.send(Command::Change(Change::Rebase {
        op: RebaseOp::Merge {
            branch: "topic".into(),
            variant: poorgit_git::MergeVariant::Regular,
        },
        accepted: Vec::new(),
        head: None,
    }));
    assert!(matches!(next(&mut events).await?, Event::Started("Merge")));
    assert!(matches!(
        next(&mut events).await?,
        Event::Rebased {
            result: Err(RebaseFailure::Conflicts { .. }),
            ..
        }
    ));
    let snapshot = refreshed(&mut events).await?;
    assert!(snapshot.files.iter().any(File::has_merge_conflicts));

    std::fs::write(dir.path().join("file1"), "both\n")?;
    git(dir.path(), &["add", "file1"])?;
    session.send(Command::Refresh);
    refreshed(&mut events).await?;
    assert!(matches!(
        next(&mut events).await?,
        Event::ConflictsResolved(stop) if stop.operation == Operation::Merge
    ));
    Ok(())
}

#[tokio::test]
async fn continues_nothing_that_has_moved_on_since_it_asked() -> Result<()> {
    let dir = repo_with_file("base\n", "base\n")?;
    let git = |args: &[&str]| git(dir.path(), args);
    let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
    git(&["switch", "-q", "-c", "topic"])?;
    for (file, content) in [("file1", "one\n"), ("file1", "two\n"), ("file2", "three\n")] {
        write(file, content)?;
        git(&["add", file])?;
        git(&["commit", "-q", "-m", content])?;
    }
    git(&["switch", "-q", "main"])?;
    write("file1", "ours\n")?;
    git(&["commit", "-q", "-am", "ours"])?;
    git(&["switch", "-q", "topic"])?;
    git(&["rebase", "-q", "main"]).expect_err("conflicts");
    write("file1", "resolved\n")?;
    git(&["add", "file1"])?;

    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let rebase = |op| {
        session.send(Command::Change(Change::Rebase {
            op,
            accepted: Vec::new(),
            head: None,
        }));
    };
    rebase(RebaseOp::Step(Operation::Rebase, OperationStep::Continue));
    assert!(matches!(
        done(&mut events).await?,
        Event::Rebased {
            result: Err(RebaseFailure::Conflicts { .. }),
            ..
        }
    ));
    refreshed(&mut events).await?;
    let todo = dir.path().join(".git/rebase-merge/git-rebase-todo");
    std::fs::write(
        &todo,
        std::fs::read_to_string(&todo)?.replace("pick", "edit"),
    )?;
    write("file1", "resolved again\n")?;
    session.send(Command::Refresh);
    let stop = match done(&mut events).await? {
        Event::ConflictsResolved(stop) => stop,
        event => anyhow::bail!("{event:?} rather than resolved conflicts"),
    };

    // Continued elsewhere, to the `edit`.
    git(&["-c", "core.editor=true", "rebase", "--continue"])?;
    let head = git(&["rev-parse", "HEAD"])?;
    write("file2", "changed\n")?;
    rebase(RebaseOp::StageAndContinue {
        stop,
        stage: vec!["file2".into()],
    });
    assert!(matches!(
        done(&mut events).await?,
        Event::Rebased { result: Err(RebaseFailure::Failed(error)), .. }
            if error.starts_with("Not continued")
    ));
    assert_eq!(git(&["rev-parse", "HEAD"])?, head);
    assert_eq!(git(&["status", "--porcelain"])?, " M file2\n");
    assert!(todo.exists(), "still at the `edit`");
    Ok(())
}

/// Has a session make the change that `start` readies, which stops for conflicts in `file1`
/// that `topic` has with `main`, resolves them beside an untracked file, changes `file1` to
/// `fixed`, if given, and continues with what is unstaged. Gives that, `git status` and the
/// file committed.
async fn continued(
    start: fn(&Path) -> Result<RebaseOp>,
    fixed: Option<&str>,
) -> Result<(Vec<BString>, String, String)> {
    let dir = repo_with_file("base", "base")?;
    let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
    git(dir.path(), &["switch", "-q", "-c", "topic"])?;
    write("file1", "theirs")?;
    git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
    git(dir.path(), &["switch", "-q", "main"])?;
    write("file1", "ours")?;
    git(dir.path(), &["commit", "-q", "-am", "ours"])?;
    let op = start(dir.path())?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let rebase = |op| {
        session.send(Command::Change(Change::Rebase {
            op,
            accepted: Vec::new(),
            head: None,
        }));
    };
    rebase(op);
    assert!(matches!(
        done(&mut events).await?,
        Event::Rebased {
            result: Err(RebaseFailure::Conflicts { .. }),
            ..
        }
    ));
    refreshed(&mut events).await?;

    write("untracked", "precious")?;
    write("file1", "resolved")?;
    session.send(Command::Refresh);
    let stop = match done(&mut events).await? {
        Event::ConflictsResolved(stop) => stop,
        event => anyhow::bail!("{event:?} rather than resolved conflicts"),
    };
    if let Some(fixed) = fixed {
        write("file1", fixed)?;
    }
    session.send(Command::FindUnstaged(stop.clone()));
    let stage = match done(&mut events).await? {
        Event::UnstagedFound { result, .. } => result.map_err(anyhow::Error::msg)?,
        event => anyhow::bail!("{event:?} rather than unstaged files"),
    };
    rebase(RebaseOp::StageAndContinue {
        stop,
        stage: stage.clone(),
    });
    assert!(matches!(
        done(&mut events).await?,
        Event::Rebased { result: Ok(()), .. }
    ));
    Ok((
        stage,
        git(dir.path(), &["status", "--porcelain"])?,
        git(dir.path(), &["show", "HEAD:file1"])?,
    ))
}

#[tokio::test]
async fn continues_without_committing_untracked_files() -> Result<()> {
    let merge: fn(&Path) -> Result<RebaseOp> = |_| {
        Ok(RebaseOp::Merge {
            branch: "topic".into(),
            variant: poorgit_git::MergeVariant::Regular,
        })
    };
    // Continuing past the first of two commits that conflict.
    let rebase: fn(&Path) -> Result<RebaseOp> = |path| {
        std::fs::write(path.join("file1"), "ours again")?;
        git(path, &["commit", "-q", "-am", "ours again"])?;
        assert!(git(path, &["rebase", "topic"]).is_err());
        std::fs::write(path.join("file1"), "first")?;
        git(path, &["add", "file1"])?;
        Ok(RebaseOp::Step(Operation::Rebase, OperationStep::Continue))
    };
    for start in [merge, rebase] {
        let (staged, status, committed) = continued(start, None).await?;
        assert_eq!(staged, [""; 0]);
        assert_eq!(status, "?? untracked\n");
        assert_eq!(committed, "resolved");

        let (staged, status, committed) = continued(start, Some("fixed")).await?;
        assert_eq!(staged, ["file1"]);
        assert_eq!(status, "?? untracked\n");
        assert_eq!(committed, "fixed");
    }
    Ok(())
}

#[tokio::test]
async fn aborts_a_squash_merge_whose_changes_are_all_discarded() -> Result<()> {
    let dir = repo_with_file("base\n", "base\n")?;
    git(dir.path(), &["switch", "-q", "-c", "topic"])?;
    std::fs::write(dir.path().join("file1"), "theirs\n")?;
    git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
    git(dir.path(), &["switch", "-q", "main"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    session.send(Command::Change(Change::Rebase {
        op: RebaseOp::SquashMerge {
            branch: "topic".into(),
            message: "squashed".into(),
            after: AfterSquashMerge::LeaveUncommitted,
        },
        accepted: Vec::new(),
        head: None,
    }));
    assert!(matches!(next(&mut events).await?, Event::Started(_)));
    assert!(matches!(
        next(&mut events).await?,
        Event::Rebased { result: Ok(()), .. }
    ));
    let snapshot = refreshed(&mut events).await?;
    assert_eq!(snapshot.operation(), Some(Operation::SquashMerge));

    session.send(Command::Change(Change::Discard {
        op: DiscardOp::Files {
            discards: poorgit_git::Discards::All,
            files: snapshot.files.clone(),
            directories: Vec::new(),
        },
        accepted: Vec::new(),
    }));
    assert!(matches!(next(&mut events).await?, Event::Started(_)));
    assert!(matches!(
        next(&mut events).await?,
        Event::Discarded { result: Ok(_), .. }
    ));
    refreshed(&mut events).await?;
    assert!(matches!(
        next(&mut events).await?,
        Event::Started("Merge/Rebase: abort")
    ));
    assert!(matches!(
        next(&mut events).await?,
        Event::Rebased {
            op: RebaseOp::Step(Operation::SquashMerge, OperationStep::Abort),
            result: Ok(()),
        }
    ));
    assert_eq!(refreshed(&mut events).await?.operation(), None);
    Ok(())
}
