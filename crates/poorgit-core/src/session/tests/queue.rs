use pretty_assertions::assert_eq;

use super::*;

#[tokio::test]
async fn makes_changes_in_the_order_sent() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let names: Vec<_> = (0..40).map(|tag| format!("v{tag}")).collect();
    for name in &names {
        session.send(create_tag(name));
    }
    let made: Vec<_> = answers(&mut events, names.len())
        .await?
        .into_iter()
        .filter_map(|event| match event {
            Event::TagDone {
                op: TagOp::Create { name, .. },
                result: Ok(()),
            } => Some(name),
            _ => None,
        })
        .collect();
    assert_eq!(made, names);
    Ok(())
}

#[tokio::test]
async fn tells_which_changes_wait_for_a_pull() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    let (session, mut events) = open_held(dir.path(), pull("main")).await?;
    session.send(create_tag("v1"));
    session.send(Command::Change(Change::StageAll));
    let_go(dir.path())?;

    let mut told = Vec::new();
    loop {
        match next_of_all(&mut events).await? {
            Event::QueueChanged(Unfinished { running, waiting }) => {
                let actions = |changes: Vec<SentChange>| {
                    let actions: Vec<_> =
                        (changes.iter()).map(|sent| sent.change.action()).collect();
                    actions.join(", ")
                };
                told.push(format!("{} | {}", actions(running), actions(waiting)));
            }
            Event::StagedAll(result) => {
                assert_eq!(result, Ok(()));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(
        told,
        [
            "Pull | ",
            "Pull | Create lightweight tag",
            "Pull | Create lightweight tag, Stage all files",
            "Create lightweight tag | Stage all files",
            "Stage all files | ",
            " | ",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn says_that_a_change_started_once_those_before_it_are_done() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    let (session, mut events) = open_held(dir.path(), pull("main")).await?;
    session.send(create_tag("v1"));
    let_go(dir.path())?;

    let mut told = Vec::new();
    loop {
        match next(&mut events).await? {
            Event::Started(action) => told.push(action),
            Event::Synced { result, .. } => {
                assert_eq!(result, Ok(()));
                told.push("pulled");
            }
            Event::TagDone { result, .. } => {
                assert_eq!(result, Ok(()));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(told, ["Pull", "pulled", "Create lightweight tag"]);
    Ok(())
}

fn push_to_origin(branch: &str) -> Command {
    Command::Change(Change::Sync(SyncOp::Push {
        branch: branch.into(),
        lease: None,
        target: poorgit_git::PushTarget::New(poorgit_git::NewUpstream {
            remote: "origin".into(),
            branch: branch.into(),
        }),
    }))
}

fn commit(summary: &str) -> Command {
    Command::Change(Change::Commit(CommitOp::Commit {
        summary: summary.into(),
        description: String::new(),
        skip_hooks: false,
    }))
}

/// What answered or cancelled each change until `count` are, by `Change::name`, those
/// cancelled together in one.
async fn outcomes(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<String>> {
    let mut outcomes = Vec::new();
    let mut seen = 0;
    while seen < count {
        let event = next(events).await?;
        if let Event::Cancelled(Cancelled { after, changes, .. }) = &event {
            seen += changes.len();
            let names: Vec<_> = changes.iter().map(Change::name).collect();
            outcomes.push(format!("{after} cancelled {}", names.join(", ")));
        } else if event.changed_repository() {
            seen += 1;
            let went = if event.is_failure() { "failed" } else { "done" };
            outcomes.push(went.into());
        }
    }
    Ok(outcomes)
}

#[tokio::test]
async fn cancels_the_push_of_a_commit_that_fails_but_not_of_another_branch() -> Result<()> {
    let (remote, dir) = behind_its_remote()?;
    let (session, mut events) = open_held(dir.path(), pull("main")).await?;
    session.send(commit("with nothing staged"));
    session.send(push_to_origin("main"));
    session.send(push_to_origin("other"));
    let_go(dir.path())?;

    assert_eq!(
        outcomes(&mut events, 4).await?,
        [
            "done",
            "failed",
            "Commit \"with nothing staged\" cancelled Push main",
            "done"
        ]
    );
    let pushed = git(remote.path(), &["branch", "--list", "other"])?;
    assert_eq!(pushed.trim(), "other");
    Ok(())
}

#[tokio::test]
async fn commits_nothing_on_the_branch_that_a_checkout_failed_to_leave() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    std::fs::write(dir.path().join("new"), "new\n")?;
    git(dir.path(), &["add", "new"])?;
    let (session, mut events) = open_held(dir.path(), pull("main")).await?;
    session.send(Command::Change(Change::Branch(BranchOp::Checkout(
        CheckoutOp::Create {
            name: "other".into(),
            base: None,
        },
    ))));
    session.send(commit("on the other branch"));
    let_go(dir.path())?;

    assert_eq!(
        outcomes(&mut events, 3).await?,
        [
            "done",
            "failed",
            "Create branch other cancelled Commit \"on the other branch\""
        ]
    );
    let subject = git(dir.path(), &["log", "-1", "--format=%s"])?;
    assert_eq!(subject.trim(), "new");
    Ok(())
}

/// The ids of the changes that run or wait, once `count` do.
async fn unfinished(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<u64>> {
    loop {
        if let Event::QueueChanged(Unfinished { running, waiting }) = next_of_all(events).await?
            && running.len() + waiting.len() == count
        {
            return Ok(running.iter().chain(&waiting).map(|sent| sent.id).collect());
        }
    }
}

#[tokio::test]
async fn stops_a_fetch_and_goes_on_to_what_waited() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    let (session, mut events) =
        open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
    session.send(create_tag("v1"));
    let [fetch, _] = unfinished(&mut events, 2).await?[..] else {
        anyhow::bail!("two were sent");
    };
    session.send(Command::Cancel(fetch));

    let done = answers(&mut events, 2).await?;
    assert!(
        matches!(
            done[..],
            [
                Event::Synced {
                    result: Err(SyncFailure::Stopped),
                    ..
                },
                Event::TagDone { result: Ok(()), .. }
            ]
        ),
        "{done:?}"
    );
    Ok(())
}

#[tokio::test]
async fn starts_what_waited_only_for_a_change_cancelled() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    let (session, mut events) =
        open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
    session.send(create_tag("v1"));
    session.send(Command::Change(Change::StageAll));
    let [_, tag, _] = unfinished(&mut events, 3).await?[..] else {
        anyhow::bail!("three were sent");
    };
    session.send(Command::Cancel(tag));

    let tag = "Create lightweight tag v1";
    assert_eq!(
        outcomes(&mut events, 2).await?,
        [format!("{tag} cancelled {tag}"), "done".into()],
        "while the fetch is held"
    );
    let_go(dir.path())?;
    assert_eq!(outcomes(&mut events, 1).await?, ["done"]);
    assert_eq!(git(dir.path(), &["tag"])?, "");
    Ok(())
}

/// A repository on `main` with a change to `file` in the way of checking out `other`, and a
/// session of it where that checkout asks about it, with a commit and a tag waiting.
async fn asked_about_a_checkout()
-> Result<(tempfile::TempDir, Session, UnboundedReceiver<Event>, u64)> {
    let (_remote, dir) = behind_its_remote()?;
    let write = |content: &str| std::fs::write(dir.path().join("file"), content);
    write("one\n")?;
    git(dir.path(), &["add", "file"])?;
    git(dir.path(), &["commit", "-qm", "on main"])?;
    git(dir.path(), &["checkout", "-q", "other"])?;
    write("other\n")?;
    git(dir.path(), &["add", "file"])?;
    git(dir.path(), &["commit", "-qm", "on other"])?;
    git(dir.path(), &["checkout", "-q", "main"])?;
    write("changed\n")?;
    std::fs::write(dir.path().join("staged"), "staged\n")?;
    git(dir.path(), &["add", "staged"])?;
    let (session, mut events) =
        open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
    session.send(create_tag("first"));
    session.send(Command::Change(Change::Branch(BranchOp::Checkout(
        CheckoutOp::Checkout("other".into()),
    ))));
    session.send(commit("meant for the other branch"));
    session.send(create_tag("v1"));
    let_go(dir.path())?;
    loop {
        if let Event::Asked { question, event } = next(&mut events).await? {
            assert!(
                matches!(
                    *event,
                    Event::BranchDone {
                        result: Err(BranchFailure::ChangesInTheWay { .. }),
                        ..
                    }
                ),
                "{event:?}"
            );
            return Ok((dir, session, events, question));
        }
    }
}

#[tokio::test]
async fn makes_an_answer_before_what_waited_for_it() -> Result<()> {
    let (dir, session, mut events, question) = asked_about_a_checkout().await?;
    let main = git(dir.path(), &["rev-parse", "main"])?;
    session.send(Command::Answer {
        question,
        change: Some(Change::Branch(BranchOp::Checkout(CheckoutOp::Create {
            name: "new".into(),
            base: None,
        }))),
    });
    assert_eq!(outcomes(&mut events, 3).await?, ["done", "done", "done"]);
    assert_eq!(head(&dir)?, "new");
    assert_eq!(git(dir.path(), &["rev-parse", "main"])?, main);
    assert_eq!(git(dir.path(), &["tag", "--points-at", "new"])?, "v1\n");
    Ok(())
}

#[tokio::test]
async fn goes_on_once_a_question_is_declined() -> Result<()> {
    let (dir, session, mut events, question) = asked_about_a_checkout().await?;
    let main = git(dir.path(), &["rev-parse", "main"])?;
    session.send(Command::Answer {
        question,
        change: None,
    });
    assert_eq!(
        outcomes(&mut events, 2).await?,
        [
            "Checkout branch other cancelled Commit \"meant for the other branch\"",
            "done"
        ]
    );
    assert_eq!(git(dir.path(), &["rev-parse", "main"])?, main);
    assert_eq!(git(dir.path(), &["tag"])?, "first\nv1\n");
    Ok(())
}

#[test]
fn quits_without_an_answer() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let (dir, session, ..) = runtime.block_on(asked_about_a_checkout())?;
    drop(session);
    drop(runtime);
    assert_eq!(git(dir.path(), &["tag"])?, "first\n");
    Ok(())
}

#[tokio::test]
async fn queues_nothing_sent_in_answer_to_the_last_change() -> Result<()> {
    let dir = repo_with_commits(1)?;
    isolate();
    let (told, mut events) = mpsc::unbounded_channel();
    let repo = Repo::open(dir.path())?;
    let session = Session::open(repo, quiet(), FetchTimes::default(), move |event| {
        let answers = matches!(event, Event::TagDone { .. });
        told.send(event).ok();
        if answers {
            // Long enough for the next change to be sent before this returns.
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    session.send(create_tag("v1"));
    while !matches!(next(&mut events).await?, Event::TagDone { .. }) {}
    session.send(Command::Change(Change::StageAll));
    loop {
        match next_of_all(&mut events).await? {
            Event::QueueChanged(Unfinished { waiting, .. }) if !waiting.is_empty() => {
                anyhow::bail!("{waiting:?} waits for nothing")
            }
            Event::StagedAll(result) => {
                assert_eq!(result, Ok(()));
                return Ok(());
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn goes_on_to_the_next_change_after_one_that_panics() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open_with(dir.path(), quiet(), FetchTimes::default(), |event| {
        if matches!(event, Event::TagDone { .. }) {
            std::thread::sleep(Duration::from_millis(100));
            panic!("as the test has it");
        }
    })?;
    session.send(create_tag("v1"));
    session.send(Command::Change(Change::StageAll));
    let done = answers(&mut events, 1).await?;
    assert!(matches!(done[..], [Event::StagedAll(Ok(()))]), "{done:?}");
    Ok(())
}

/// The tags made of two sent while everything is being staged, once the session is closed, by
/// `leave` first.
fn tags_made_once_left(leave: impl FnOnce(&Session)) -> Result<String> {
    let dir = repo_with_commits(1)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let (started, has_started) = std::sync::mpsc::channel();
    let (session, _events) = runtime.block_on(async {
        let (session, events) =
            open_with(dir.path(), quiet(), FetchTimes::default(), move |event| {
                if matches!(event, Event::StagedAll(_)) {
                    started.send(()).ok();
                    std::thread::sleep(Duration::from_millis(200));
                }
            })?;
        session.send(Command::Change(Change::StageAll));
        for name in ["v1", "v2"] {
            session.send(create_tag(name));
        }
        anyhow::Ok((session, events))
    })?;
    has_started.recv_timeout(Duration::from_secs(60))?;
    leave(&session);
    drop(session);
    drop(runtime);
    git(dir.path(), &["tag"])
}

#[test]
fn quits_once_the_changes_sent_are_made() -> Result<()> {
    assert_eq!(tags_made_once_left(|_| {})?, "v1\nv2\n");
    Ok(())
}

#[test]
fn quits_without_the_changes_dropped() -> Result<()> {
    assert_eq!(
        tags_made_once_left(|session| session.send(Command::DropWaiting))?,
        ""
    );
    Ok(())
}

#[tokio::test]
async fn checks_out_only_once_a_pull_is_done() -> Result<()> {
    let (remote, dir) = behind_its_remote()?;
    let before = git(dir.path(), &["rev-parse", "other"])?;
    let (session, mut events) = open_held(dir.path(), pull("main")).await?;
    session.send(Command::Change(Change::Branch(BranchOp::Checkout(
        CheckoutOp::Checkout("other".into()),
    ))));
    // Long enough for a checkout that doesn't wait.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(head(&dir)?, "main");
    let_go(dir.path())?;

    let done = answers(&mut events, 2).await?;
    assert!(
        matches!(
            &done[..],
            [
                Event::Synced { result: Ok(()), .. },
                Event::BranchDone { result: Ok(()), .. }
            ]
        ),
        "{done:?}"
    );
    assert_eq!(head(&dir)?, "other");
    assert_eq!(git(dir.path(), &["rev-parse", "other"])?, before);
    assert_eq!(
        git(dir.path(), &["rev-parse", "main"])?,
        git(remote.path(), &["rev-parse", "main"])?
    );
    Ok(())
}

#[tokio::test]
async fn pulls_into_no_branch_but_the_one_asked_for() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    let before = git(dir.path(), &["rev-parse", "other"])?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(Command::Change(Change::Branch(BranchOp::Checkout(
        CheckoutOp::Checkout("other".into()),
    ))));
    session.send(pull("main"));

    let done = answers(&mut events, 2).await?;
    let Some(Event::Synced { result, .. }) = done.last() else {
        anyhow::bail!("{done:?} rather than a pull last");
    };
    let refused = "Cannot pull 'main', as it is no longer checked out";
    assert_eq!(result, &Err(SyncFailure::Failed(refused.into())));
    assert_eq!(git(dir.path(), &["rev-parse", "other"])?, before);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn commits_while_a_push_runs() -> Result<()> {
    let (_remote, dir) = behind_its_remote()?;
    let hook = dir.path().join(".git/hooks/pre-push");
    let slow = "#!/bin/sh\ntouch pushing\nwhile [ -e pushing -a ! -e go ]; do sleep 0.02; done\n";
    poorgit_git::test_support::write_executable(&hook, slow)?;
    std::fs::write(dir.path().join("new"), "new\n")?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

    session.send(push_to_origin("other"));
    until_exists(&dir.path().join("pushing")).await?;
    session.send(Command::Change(Change::StageAll));
    session.send(commit("meanwhile"));
    let local = answers(&mut events, 2).await?;
    assert!(
        matches!(
            &local[..],
            [
                Event::StagedAll(Ok(())),
                Event::Committed { result: Ok(()), .. }
            ]
        ),
        "{local:?}"
    );
    let_go(dir.path())?;
    let pushed = answers(&mut events, 1).await?;
    assert!(
        matches!(&pushed[..], [Event::Synced { result: Ok(()), .. }]),
        "{pushed:?}"
    );
    Ok(())
}
