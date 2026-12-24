//! A rebase with the built `poorgit-sequence-editor`, as a native frontend's session runs it.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use poorgit_core::{Change, Command, Event, FetchTimes, RebaseOp, Session, Settings};
use poorgit_git::Repo;
use poorgit_git::test_support::{git, isolate};

#[test]
fn rewords_an_older_commit() -> Result<()> {
    isolate();
    let dir = tempfile::tempdir()?;
    git(dir.path(), &["init", "-q", "-b", "main"])?;
    for subject in ["one", "two", "three"] {
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", subject],
        )?;
    }
    let hash = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
    let settings = Settings {
        sequence_editor: Some(env!("CARGO_BIN_EXE_poorgit-sequence-editor").into()),
        ..Settings::default()
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let _guard = runtime.enter();
    let (sender, events) = channel();
    let repo = Repo::open(dir.path())?;
    let session = Session::open(repo, settings, FetchTimes::default(), move |event| {
        if sender.send(event).is_err() {
            // The test has what it waited for.
        }
    });

    session.send(Command::Change(Change::Rebase {
        op: RebaseOp::Reword {
            hash,
            summary: "reworded".into(),
            description: String::new(),
        },
        accepted: Vec::new(),
        head: None,
    }));

    let deadline = Instant::now() + Duration::from_secs(10);
    let result = loop {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Event::Rebased { result, .. }) => break result,
            Ok(_) => {}
            Err(error) => bail!("the rebase never ended: {error}"),
        }
    };
    assert_eq!(result, Ok(()));
    let subjects = git(dir.path(), &["log", "--format=%s"])?;
    assert_eq!(subjects, "three\nreworded\none\n");
    Ok(())
}
