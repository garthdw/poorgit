use pretty_assertions::assert_eq;

use super::*;

/// The git commands logged until everything is staged, which this asks for.
async fn logged_staging_all(
    session: &Session,
    events: &mut UnboundedReceiver<Event>,
) -> Result<Vec<String>> {
    session.send(Command::Change(Change::StageAll));
    let mut logged = Vec::new();
    loop {
        match next_of_all(events).await? {
            Event::CommandLogged(Logged::Command(command)) => logged.push(command),
            Event::StagedAll(result) => {
                result.map_err(anyhow::Error::msg)?;
                return Ok(logged);
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn keeps_the_command_logs_of_two_sessions_apart() -> Result<()> {
    let dir = repo_with_file("one\n", "two\n")?;
    let other_dir = repo_with_file("one\n", "two\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let (other, mut other_events) = open(other_dir.path(), quiet(), FetchTimes::default())?;

    let logged = logged_staging_all(&session, &mut events).await?;
    let other_logged = logged_staging_all(&other, &mut other_events).await?;

    assert_eq!(logged, ["git add -A"]);
    assert_eq!(other_logged, ["git add -A"], "nothing of the first's");
    Ok(())
}

#[tokio::test]
async fn stages_lines() -> Result<()> {
    let dir = repo_with_file("one\n", "one\ntwo\nthree\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Change(Change::Stage(unstaged_lines(&[2]))));

    let staged = made(&mut events).await?;
    assert!(
        matches!(&staged, Event::Staged(Ok(warnings)) if warnings.is_empty()),
        "{staged:?}"
    );
    assert_eq!(index(&dir)?, "one\ntwo\n");
    Ok(())
}

#[tokio::test]
async fn toggles_whether_files_are_staged() -> Result<()> {
    let dir = repo_with_file("one\n", "two\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    session.send(Command::Refresh);
    let files = refreshed(&mut events).await?.files;

    for (action, in_index) in [("Stage file", "two\n"), ("Unstage file", "one\n")] {
        session.send(Command::Change(Change::ToggleStaged(files.clone())));
        let started = next(&mut events).await?;
        assert!(
            matches!(started, Event::Started(started) if started == action),
            "{started:?}"
        );
        let staged = next(&mut events).await?;
        assert!(matches!(staged, Event::Staged(Ok(_))), "{staged:?}");
        assert_eq!(index(&dir)?, in_index);
        refreshed(&mut events).await?;
    }
    Ok(())
}

#[tokio::test]
async fn stages_everything() -> Result<()> {
    let dir = repo_with_file("one\n", "two\n")?;
    std::fs::write(dir.path().join("new"), "new\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Change(Change::StageAll));

    let staged = made(&mut events).await?;
    assert!(matches!(staged, Event::StagedAll(Ok(()))), "{staged:?}");
    assert_eq!(
        git(dir.path(), &["status", "--short"])?,
        "M  file1\nA  new\n"
    );
    Ok(())
}

#[tokio::test]
async fn ignores_a_file() -> Result<()> {
    let dir = repo_with_file("one\n", "two\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let ignore = |path: &str| {
        session.send(Command::Change(Change::Ignore {
            path: path.into(),
            untrack: true,
            ignore_in: poorgit_git::IgnoreIn::Exclude,
        }));
    };

    ignore("file1");
    let ignored = made(&mut events).await?;
    assert!(matches!(ignored, Event::FileWritten(Ok(()))), "{ignored:?}");
    assert_eq!(git(dir.path(), &["status", "--short"])?, "D  file1\n");
    refreshed(&mut events).await?;

    ignore(".gitignore");
    let refused = made(&mut events).await?;
    assert!(matches!(refused, Event::FileWritten(Err(_))), "{refused:?}");
    Ok(())
}

#[tokio::test]
async fn discards_once_what_it_loses_is_accepted() -> Result<()> {
    let dir = repo_with_file("one\n", "one\ntwo\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let op = DiscardOp::Lines {
        files: unstaged_lines(&[2]),
        ask: true,
    };

    session.send(Command::Change(Change::Discard {
        op: op.clone(),
        accepted: Vec::new(),
    }));
    let Event::Discarded {
        result: Err(LossFailure::Losing(losses)),
        ..
    } = next(&mut events).await?
    else {
        anyhow::bail!("not asked what it loses");
    };
    assert!(!losses.is_empty());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("file1"))?,
        "one\ntwo\n"
    );

    session.send(Command::Change(Change::Discard {
        op: op.clone(),
        accepted: losses,
    }));
    let started = next(&mut events).await?;
    assert!(
        matches!(started, Event::Started("Apply patch")),
        "{started:?}"
    );
    let discarded = next(&mut events).await?;
    assert!(
        matches!(&discarded, Event::Discarded { op: done, result: Ok(()) } if *done == op),
        "{discarded:?}"
    );
    assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, "one\n");
    refreshed(&mut events).await?;
    Ok(())
}

/// The result of a change to the branches, after which the session refreshes.
async fn branch_done(events: &mut UnboundedReceiver<Event>) -> Result<Result<(), BranchFailure>> {
    let result = match made(events).await? {
        Event::BranchDone { result, .. } => result,
        event => anyhow::bail!("{event:?} rather than a branch change"),
    };
    refreshed(events).await?;
    Ok(result)
}

#[tokio::test]
async fn creates_and_checks_out_branches() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Change(Change::Branch(BranchOp::Checkout(
        CheckoutOp::Create {
            name: "topic".into(),
            base: None,
        },
    ))));
    assert_eq!(branch_done(&mut events).await?, Ok(()));
    assert_eq!(head(&dir)?, "topic");

    session.send(Command::Change(Change::Branch(BranchOp::Checkout(
        CheckoutOp::Checkout("main".into()),
    ))));
    assert_eq!(branch_done(&mut events).await?, Ok(()));
    assert_eq!(head(&dir)?, "main");

    session.send(Command::Change(Change::Branch(BranchOp::Checkout(
        CheckoutOp::Checkout("gone".into()),
    ))));
    assert_eq!(
        branch_done(&mut events).await?,
        Err(BranchFailure::NotFound)
    );
    Ok(())
}

#[tokio::test]
async fn checks_out_stashing_changes_around_it() -> Result<()> {
    let dir = repo_with_file("one\n", "one\n")?;
    git(dir.path(), &["branch", "topic"])?;
    std::fs::write(dir.path().join("file1"), "two\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Change(Change::Checkout(Checkout {
        op: CheckoutOp::Checkout("topic".into()),
        stashes: true,
        accepted: Vec::new(),
    })));

    assert_eq!(branch_done(&mut events).await?, Ok(()));
    assert_eq!(head(&dir)?, "topic");
    assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, "two\n");
    Ok(())
}

#[tokio::test]
async fn checks_out_over_what_is_in_the_way_once_accepted() -> Result<()> {
    let dir = repo_with_file("1\n2\n3\n4\n5\n", "1\n2\n3\n4\n5\n")?;
    let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
    git(dir.path(), &["switch", "-q", "-c", "topic"])?;
    write("file1", "topic\n2\n3\n4\n5\n")?;
    write("local.conf", "theirs\n")?;
    git(dir.path(), &["add", "."])?;
    git(dir.path(), &["commit", "-q", "-m", "topic"])?;
    git(dir.path(), &["switch", "-q", "main"])?;
    write(".git/info/exclude", "local.conf\n")?;
    write("local.conf", "mine\n")?;
    write("file1", "1\n2\n3\n4\nmine\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let checkout = CheckoutOp::Checkout("topic".into());
    let accepted = vec![DiscardLoss::Ignored(vec!["local.conf".into()])];
    let answered = |stashes| {
        Change::Checkout(Checkout {
            op: checkout.clone(),
            stashes,
            accepted: accepted.clone(),
        })
    };

    for (change, expected) in [
        (
            Change::Branch(BranchOp::Checkout(checkout.clone())),
            Err(BranchFailure::Losing(accepted.clone())),
        ),
        (
            answered(false),
            Err(BranchFailure::ChangesInTheWay {
                accepted: accepted.clone(),
            }),
        ),
        (answered(true), Ok(())),
    ] {
        session.send(Command::Change(change));
        assert_eq!(branch_done(&mut events).await?, expected);
    }

    assert_eq!(
        std::fs::read_to_string(dir.path().join("file1"))?,
        "topic\n2\n3\n4\nmine\n"
    );
    assert_eq!(git(dir.path(), &["stash", "list"])?, "");
    Ok(())
}

#[tokio::test]
async fn adds_a_worktree() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let worktree = tempfile::tempdir()?;
    let path = worktree.path().join("added").to_string_lossy().into_owned();
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Change(Change::AddWorktree {
        path: path.clone(),
        base: "main".into(),
        branch: Some("added".into()),
    }));

    match made(&mut events).await? {
        Event::WorktreeAdded {
            path: added,
            result,
        } => {
            assert_eq!(added, path);
            assert_eq!(result, Ok(()));
        }
        event => anyhow::bail!("{event:?} rather than a worktree added"),
    }
    let branch = git(Path::new(&path), &["branch", "--show-current"])?;
    assert_eq!(branch.trim(), "added");
    Ok(())
}

#[tokio::test]
async fn reads_a_branchs_commits() -> Result<()> {
    let dir = repo_with_commits(3)?;
    git(dir.path(), &["branch", "topic", "main~1"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let of = CommitsOf::new("refs/heads/topic");

    session.send(Command::LoadBranchCommits {
        of: of.clone(),
        limit: Some(1),
        reload: true,
    });

    match next(&mut events).await? {
        Event::BranchCommitsLoaded {
            of: read,
            limit,
            reload,
            result,
        } => {
            assert_eq!((read, limit, reload), (of, Some(1), true));
            let commits = result.map_err(anyhow::Error::msg)?.commits;
            let names: Vec<_> = commits.iter().map(|c| c.subject.as_str()).collect();
            assert_eq!(names, ["2"]);
        }
        event => anyhow::bail!("{event:?} rather than commits"),
    }
    Ok(())
}

#[tokio::test]
async fn reads_the_commits_a_filter_leaves() -> Result<()> {
    let dir = repo_with_commits(1)?;
    std::fs::write(dir.path().join("only"), "text\n")?;
    git(dir.path(), &["add", "only"])?;
    git(dir.path(), &["commit", "-q", "-m", "only"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let filter = poorgit_git::LogFilter::Path("only".into());
    let subjects = |result: Result<crate::GraphedCommits, String>| -> Result<Vec<String>> {
        let commits = result.map_err(anyhow::Error::msg)?.commits.into_iter();
        Ok(commits.map(|commit| commit.subject).collect())
    };

    session.send(Command::LoadFilteredCommits {
        filter: filter.clone(),
        limit: Some(2),
    });
    match next(&mut events).await? {
        Event::FilteredCommitsLoaded {
            filter: read,
            limit,
            result,
        } => {
            assert_eq!((&read, limit), (&filter, Some(2)));
            assert_eq!(subjects(result)?, ["only"]);
        }
        event => anyhow::bail!("{event:?} rather than commits"),
    }

    session.send(Command::LoadBranchCommits {
        of: CommitsOf {
            filter: Some(filter),
            ..CommitsOf::new("refs/heads/main")
        },
        limit: None,
        reload: false,
    });
    match next(&mut events).await? {
        Event::BranchCommitsLoaded { result, .. } => assert_eq!(subjects(result)?, ["only"]),
        event => anyhow::bail!("{event:?} rather than commits"),
    }
    Ok(())
}

#[tokio::test]
async fn finds_a_branchs_base_branch() -> Result<()> {
    let dir = repo_with_commits(1)?;
    git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::FindBaseBranch("topic".into()));

    match next(&mut events).await? {
        Event::BaseBranchFound { branch, result } => {
            assert_eq!(branch, "topic");
            assert_eq!(result, Ok(Some("refs/heads/main".into())));
        }
        event => anyhow::bail!("{event:?} rather than a base branch"),
    }
    Ok(())
}

/// How the change sent went, whether or not it started.

#[tokio::test]
async fn stashes_and_applies_once_what_it_loses_is_accepted() -> Result<()> {
    let dir = repo_with_file("one\n", "one\n")?;
    std::fs::write(dir.path().join("ignored"), "stashed\n")?;
    git(dir.path(), &["add", "ignored"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    let push = StashOp::Push {
        kind: poorgit_git::StashKind::Tracked,
        message: "wip".into(),
    };
    session.send(Command::Change(Change::Stash {
        op: push.clone(),
        accepted: Vec::new(),
    }));
    assert!(matches!(
        next(&mut events).await?,
        Event::Started("Stash all changes")
    ));
    assert!(matches!(
        next(&mut events).await?,
        Event::StashDone { op, result: Ok(()) } if op == push
    ));
    refreshed(&mut events).await?;

    // Recreate the file as ignored so applying the stash would overwrite it.
    std::fs::write(dir.path().join(".git/info/exclude"), "ignored\n")?;
    std::fs::write(dir.path().join("ignored"), "mine\n")?;
    let hash = git(dir.path(), &["rev-parse", "stash@{0}"])?
        .trim()
        .to_owned();
    let apply = StashOp::Apply(hash);
    session.send(Command::Change(Change::Stash {
        op: apply.clone(),
        accepted: Vec::new(),
    }));
    let losses = match next(&mut events).await? {
        Event::StashDone {
            op,
            result: Err(LossFailure::Losing(losses)),
        } => {
            assert_eq!(op, apply);
            losses
        }
        event => anyhow::bail!("{event:?} rather than what applying loses"),
    };
    assert_eq!(losses, [DiscardLoss::Ignored(vec!["ignored".into()])]);

    session.send(Command::Change(Change::Stash {
        op: apply.clone(),
        accepted: losses,
    }));
    assert!(matches!(
        next(&mut events).await?,
        Event::Started("Apply stash")
    ));
    assert!(matches!(
        next(&mut events).await?,
        Event::StashDone { op, result: Ok(()) } if op == apply
    ));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ignored"))?,
        "stashed\n"
    );
    Ok(())
}

#[tokio::test]
async fn creates_and_deletes_tags() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    let create = TagOp::Create {
        name: "v1.0".into(),
        at: None,
        message: String::new(),
    };
    session.send(Command::Change(Change::Tag(create.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::TagDone { op, result: Ok(()) } if op == create
    ));
    assert_eq!(git(dir.path(), &["tag", "--list"])?, "v1.0\n");
    refreshed(&mut events).await?;

    let delete = TagOp::Delete("v1.0".into());
    session.send(Command::Change(Change::Tag(delete.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::TagDone { op, result: Ok(()) } if op == delete
    ));
    assert_eq!(git(dir.path(), &["tag", "--list"])?, "");
    Ok(())
}

#[tokio::test]
async fn adds_a_submodule() -> Result<()> {
    let upstream = repo_with_commits(1)?;
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let add = SubmoduleOp::Add {
        name: "lib".into(),
        path: "deps/lib".into(),
        url: upstream.path().to_string_lossy().into_owned(),
    };
    session.send(Command::Change(Change::Submodule(add.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::SubmoduleDone { op, result: Ok(()) } if op == add
    ));
    let snapshot = refreshed(&mut events).await?;
    let [submodule] = &snapshot.submodules[..] else {
        anyhow::bail!("{:?}", snapshot.submodules);
    };
    assert!(submodule.checked_out);
    assert_eq!(submodule.name, "lib");
    Ok(())
}

#[tokio::test]
async fn adds_edits_and_removes_remotes() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    let add = RemoteOp::Add {
        name: "origin".into(),
        url: "https://example.com/one.git".into(),
    };
    session.send(Command::Change(Change::Remote(add.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::RemoteDone { op, result: Ok(()) } if op == add
    ));
    refreshed(&mut events).await?;
    assert_eq!(
        git(dir.path(), &["remote", "get-url", "origin"])?.trim(),
        "https://example.com/one.git"
    );

    let edit = RemoteOp::Edit {
        name: "origin".into(),
        new_name: "upstream".into(),
        url: "https://example.com/two.git".into(),
    };
    session.send(Command::Change(Change::Remote(edit.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::RemoteDone { op, result: Ok(()) } if op == edit
    ));
    refreshed(&mut events).await?;
    assert_eq!(
        git(dir.path(), &["remote", "get-url", "upstream"])?.trim(),
        "https://example.com/two.git"
    );

    let remove = RemoteOp::Remove("upstream".into());
    session.send(Command::Change(Change::Remote(remove.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::RemoteDone { op, result: Ok(()) } if op == remove
    ));
    assert_eq!(git(dir.path(), &["remote"])?, "");
    Ok(())
}

#[tokio::test]
async fn commits_and_requests_terminal_when_needed() -> Result<()> {
    let dir = repo_with_file("one\n", "two\n")?;
    git(dir.path(), &["add", "file1"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    let commit = CommitOp::Commit {
        summary: "update file1".into(),
        description: String::new(),
        skip_hooks: false,
    };
    session.send(Command::Change(Change::Commit(commit.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::Committed { op, result: Ok(()) } if op == commit
    ));
    refreshed(&mut events).await?;
    assert_eq!(
        git(dir.path(), &["log", "-1", "--format=%s"])?.trim(),
        "update file1"
    );

    session.send(Command::Change(Change::Commit(CommitOp::InEditor {
        message: Some("typed".into()),
        skip_hooks: true,
    })));
    assert!(matches!(
        made(&mut events).await?,
        Event::TerminalRequested(command)
            if command.args == ["commit", "--no-verify", "--edit", "-m", "typed"]
    ));
    session.send(Command::TerminalFinished(Ok(())));
    assert!(matches!(
        next(&mut events).await?,
        Event::Committed {
            op: CommitOp::InEditor { .. },
            result: Ok(()),
        }
    ));
    refreshed(&mut events).await?;

    git(dir.path(), &["config", "tag.gpgSign", "true"])?;
    let lightweight = TagOp::Create {
        name: "light".into(),
        at: None,
        message: String::new(),
    };
    session.send(Command::Change(Change::Tag(lightweight.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::TagDone { op, result: Ok(()) } if op == lightweight
    ));
    refreshed(&mut events).await?;

    let tag = TagOp::Create {
        name: "v1".into(),
        at: None,
        message: "notes".into(),
    };
    session.send(Command::Change(Change::Tag(tag.clone())));
    assert!(matches!(
        made(&mut events).await?,
        Event::TerminalRequested(_)
    ));
    session.send(Command::TerminalFinished(Ok(())));
    assert!(matches!(
        next(&mut events).await?,
        Event::TagDone { op, result: Ok(()) } if op == tag
    ));
    refreshed(&mut events).await?;

    git(dir.path(), &["config", "commit.gpgSign", "true"])?;
    let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
    let reword = RebaseOp::Reword {
        hash: head,
        summary: "reworded".into(),
        description: String::new(),
    };
    session.send(Command::Change(Change::Rebase {
        op: reword.clone(),
        accepted: Vec::new(),
        head: None,
    }));
    assert!(matches!(next(&mut events).await?, Event::Started(_)));
    assert!(matches!(
        next(&mut events).await?,
        Event::TerminalRequested(_)
    ));
    session.send(Command::TerminalFinished(Ok(())));
    assert!(matches!(
        next(&mut events).await?,
        Event::Rebased { op, result: Ok(()) } if op == reword
    ));
    Ok(())
}

#[tokio::test]
async fn compares_a_branch_with_its_main_branch() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let base = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
    git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
    std::fs::write(dir.path().join("topic"), "one\ntwo\n")?;
    git(dir.path(), &["add", "topic"])?;
    git(dir.path(), &["commit", "-q", "-m", "topic"])?;
    let tip = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::CompareBranch("topic".into()));
    let Event::BranchCompared {
        branch,
        result: Ok(Some(compared)),
    } = next(&mut events).await?
    else {
        anyhow::bail!("topic compared with main");
    };
    assert_eq!(branch, "topic");
    assert_eq!(
        (
            compared.comparison.merge_base.as_str(),
            compared.comparison.tip.as_str()
        ),
        (base.as_str(), tip.as_str())
    );
    let files: Vec<_> = compared
        .changes
        .files
        .iter()
        .map(|file| &file.path)
        .collect();
    assert_eq!(files, ["topic"]);
    assert_eq!(
        compared.line_counts.get(b"topic".as_bstr()),
        Some(&Some(LineCounts {
            added: 2,
            deleted: 0
        }))
    );

    session.send(Command::CompareBranch("main".into()));
    assert!(matches!(
        next(&mut events).await?,
        Event::BranchCompared { branch, result: Ok(None) } if branch == "main"
    ));
    Ok(())
}

#[tokio::test]
async fn loads_commit_details_builds_patches_and_undoes() -> Result<()> {
    let dir = repo_with_file("one\n", "one\n")?;
    let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
    let parent = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::LoadCommitMessage {
        id: 1,
        hash: head.clone(),
    });
    assert!(matches!(
        next(&mut events).await?,
        Event::CommitMessageLoaded { id: 1, hash, result: Ok(message) }
            if hash == head && message.trim() == "file1"
    ));

    session.send(Command::LoadCommitFiles {
        id: 2,
        hash: head.clone(),
        since: None,
    });
    assert!(matches!(
        next(&mut events).await?,
        Event::CommitFilesLoaded { id: 2, hash, result: Ok(changes) }
            if hash == head && changes.files.iter().any(|file| file.path == "file1")
    ));

    session.send(Command::FindCommit("HEAD~1".into()));
    assert!(matches!(
        next(&mut events).await?,
        Event::CommitNamed { name, result: Ok(hash) } if name == "HEAD~1" && hash == parent
    ));
    session.send(Command::FindCommit("nope".into()));
    assert!(matches!(
        next(&mut events).await?,
        Event::CommitNamed { result: Err(error), .. }
            if error == "There is no commit called 'nope'"
    ));

    session.send(Command::LoadCommitFiles {
        id: 3,
        hash: parent.clone(),
        since: Some(head.clone()),
    });
    assert!(matches!(
        next(&mut events).await?,
        Event::CommitFilesLoaded { id: 3, hash, result: Ok(changes) }
            if hash == parent && changes.parent.as_ref() == Some(&head)
                && changes.files.iter().any(|file| file.short_status == *b"D ")
    ));

    for from in [Some(parent.clone()), None] {
        let diff = CountedDiff {
            range: (from, head.clone()),
            ignore_whitespace: false,
            rename_threshold: 50,
            hides_generated: false,
        };
        session.send(Command::CountLines(diff.clone()));
        assert!(matches!(
            next(&mut events).await?,
            Event::LinesCounted { diff: counted, result: Ok(counts) }
                if counted == diff && counts.contains_key(b"file1".as_bstr())
        ));
    }

    let mut patch = CustomPatch::new(head.clone(), true);
    patch.set_file("file1", true);
    session.send(Command::ReadText(crate::TextToCopy::Patch(patch)));
    assert!(matches!(
        next(&mut events).await?,
        Event::Started("Copy patch to clipboard")
    ));
    assert!(matches!(
        next(&mut events).await?,
        Event::TextRead { what: "Patch", result: Ok(text) } if text.contains("file1")
    ));

    session.send(Command::FindFixupBase);
    assert!(matches!(
        next(&mut events).await?,
        Event::FixupBaseFound(Err(error)) if error == "No changed files"
    ));

    session.send(Command::Change(Change::Undo {
        step: undo::Step::SoftReset(parent.clone()),
        direction: UndoDirection::Undo,
        head: None,
    }));
    assert!(matches!(
        made(&mut events).await?,
        Event::Undone {
            direction: UndoDirection::Undo,
            result: Ok(()),
        }
    ));
    assert_eq!(git(dir.path(), &["rev-parse", "HEAD"])?.trim(), parent);
    Ok(())
}
