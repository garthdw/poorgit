use pretty_assertions::assert_eq;

use super::*;

#[tokio::test]
async fn syncs_with_a_remote_and_reports_pre_push_hooks() -> Result<()> {
    let upstream = tempfile::tempdir()?;
    git(upstream.path(), &["init", "-q", "--bare", "-b", "main"])?;
    let dir = repo_with_commits(1)?;
    let url = upstream.path().to_string_lossy().into_owned();
    git(dir.path(), &["remote", "add", "origin", &url])?;

    #[cfg(unix)]
    {
        let hook = dir.path().join(".git/hooks/pre-push");
        poorgit_git::test_support::write_executable(&hook, "#!/bin/sh\nexit 0\n")?;
    }

    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let push = SyncOp::Push {
        branch: "main".into(),
        lease: None,
        target: poorgit_git::PushTarget::New(poorgit_git::NewUpstream {
            remote: "origin".into(),
            branch: "main".into(),
        }),
    };
    session.send(Command::Change(Change::Sync(push.clone())));

    assert!(matches!(next(&mut events).await?, Event::Started("Push")));
    #[cfg(unix)]
    {
        assert!(matches!(next(&mut events).await?, Event::HookStarted));
        assert!(matches!(
            next(&mut events).await?,
            Event::HookFinished { failed: false }
        ));
    }
    match next(&mut events).await? {
        Event::Synced { op, result } => {
            assert_eq!(op, push);
            assert_eq!(result, Ok(()));
        }
        event => anyhow::bail!("{event:?} rather than a sync result"),
    }
    refreshed(&mut events).await?;

    session.send(Command::Change(Change::Sync(SyncOp::Fetch)));
    match made(&mut events).await? {
        Event::Synced { op, result } => {
            assert_eq!(op, SyncOp::Fetch);
            assert_eq!(result, Ok(()));
        }
        event => anyhow::bail!("{event:?} rather than a fetch result"),
    }
    Ok(())
}

#[tokio::test]
async fn answers_and_cancels_credential_requests() -> Result<()> {
    let dir = repo_with_commits(1)?;
    let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
    let shared = session.shared.clone();
    let (answered, answers) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..3 {
            if answered
                .send(shared.ask_for_credential(Credential::Password))
                .is_err()
            {
                return;
            }
        }
    });

    assert!(matches!(
        next(&mut events).await?,
        Event::CredentialRequested(Credential::Password)
    ));
    session.send(Command::AnswerCredential("secret".into()));
    assert_eq!(
        answers.recv_timeout(Duration::from_secs(5))?,
        Some("secret".into())
    );

    // The second request is cancelled when the session is dropped, and the third arrives
    // after it is gone.
    assert!(matches!(
        next(&mut events).await?,
        Event::CredentialRequested(Credential::Password)
    ));
    drop(session);
    for _ in 0..2 {
        assert_eq!(answers.recv_timeout(Duration::from_secs(5))?, None);
    }
    Ok(())
}
